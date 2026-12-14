param(
    [Parameter(Mandatory)][string]$RepoRoot,
    [Parameter(Mandatory)][string]$ScratchRoot
)
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$utf8 = New-Object System.Text.UTF8Encoding($false)
function Write-Lf([string]$Path, [string]$Text) {
    $dir = Split-Path -Parent $Path
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    [System.IO.File]::WriteAllText($Path, ($Text -replace "`r`n", "`n"), $utf8)
}

$work = Join-Path $ScratchRoot "work"
$lib = Join-Path $work "Marklore 示例"
if (Test-Path $lib) { Remove-Item -Recurse -Force $lib }
Copy-Item -Recurse -Force (Join-Path $RepoRoot "assets\showcase\zh") $lib

$sec02 = Join-Path $lib "02-理工与排版"

# 1. Compact full-window showcase note (formulas + \tag + table + section fold rails + backlinks)
Write-Lf (Join-Path $sec02 "频谱估计与窗函数.md") @"
# 频谱估计与窗函数

有限采样会将连续信号截断在观测区间内，时域加窗对应频域卷积，因此谱分辨率与旁瓣抑制需要在同一组参数中权衡。

## 连续频谱与能量守恒

对平方可积信号 `$f \in L^2(\mathbb{R})$`，傅里叶变换与帕塞瓦尔能量恒等式满足（参见[卷积定理](卷积定理.md#thm-conv)）：

<a id="eq-energy"></a>

`$$
\hat{f}(\omega) = \int_{-\infty}^{\infty} f(t)e^{-i\omega t}\,dt, \qquad \|f\|_2^2 = \frac{1}{2\pi}\int_{-\infty}^{\infty} |\hat{f}(\omega)|^2\,d\omega \tag{1}
`$$

## 常用窗函数主瓣与旁瓣指标

实际测量只能截取有限长度 `$N$` 的样本，乘以窗函数 `$w[n]$` 后会引起**谱泄漏**。下表对比三类常用窗函数的频域特性：

| 窗函数 | 波形示意 | 主瓣宽度 | 峰值旁瓣 (dB) | 能量范数 |
|---|---|---|---:|---|
| 矩形窗 (Rectangular) | ![矩形窗](assets/window-icon-rect.svg) | `$4\pi / N$` | -13.3 | `$\|w\|_2 = \sqrt{N}$` |
| 汉宁窗 (Hann) | ![汉宁窗](assets/window-icon-hann.svg) | `$8\pi / N$` | -31.5 | `$\|w\|_2 = \sqrt{3N/8}$` |
| 布莱克曼窗 (Blackman) | 极低旁瓣包络 | `$12\pi / N$` | -58.1 | `$|W(\omega)| = O(\omega^{-3})$` |

---

## 采样参数核对

当相邻谱峰间距小于主瓣半宽 `$\Delta\omega = 4\pi/N$` 时，应优先延长观测长度 `$N$`，再按动态范围选择窗函数与[抗混叠采样率](采样与图表.md)。
"@

# 2. Bilingual serif typography + section fold guide rails + --- + <details>
Write-Lf (Join-Path $sec02 "双语谱分析与折叠.md") @"
# 双语谱分析与章节折叠 · Spectral Localization

## 1. 时频局部化权衡 · Time–Frequency Trade-off

For a smooth window `$w \in \mathcal{S}(\mathbb{R})$`, decay in the frequency domain is governed by boundary regularity. 在离散谱估计中，窗函数在端点处的高阶连续导数直接决定了旁瓣包络的渐近衰减速率，从而抑制强窄带干扰向邻近频带的泄漏。

<details open>
<summary>推导摘要 · Integration by Parts & Boundary Cancellation</summary>

若 `$w(t)$` 在区间 `$[-T/2, T/2]$` 端点处具有 `$m-1$` 阶连续且为零的导数，分部积分给出 `$\hat{w}(\omega) = (i\omega)^{-m}\widehat{w^{(m)}}(\omega)$`，故高频旁瓣以 `$|\omega|^{-m}$` 速率衰减。

</details>

### 1.1 渐近旁瓣上界 · Asymptotic Sidelobe Bound

对汉宁窗 `$w_{\mathrm{Hann}}(t) = \frac{1}{2}(1 + \cos(2\pi t/T))$`，端点一阶导数连续，其旁瓣按 `$-18\text{ dB/oct}$` 快速滚降。

---

## 2. 观测窗口选型 · Window Selection Guidelines

When two sinusoids have comparable amplitudes but close frequencies `$\Delta f \approx 1/T$`, main-lobe width dominates resolution; 当弱信号紧邻强干扰分量时，则应优先选择旁瓣更低的余弦组合窗以换取足够的动态范围。
"@

# 3. Compact WYSIWYG in-place editing note (inline formula + raw unpadded table + side-by-side images)
Write-Lf (Join-Path $sec02 "原位编辑与保真保存.md") @"
# 原位编辑与保真保存

抗混叠设计要求采样频率满足 `$f_s \ge 2B$`，在模拟滤波器存在有限过渡带时通常预留额外带宽裕量，避免高频分量折返到基带。

| 滤波器阶数 |   采样率下界 | 阻带衰减   |
|---|---:|---:|
| 4 阶巴特沃斯 |   2.0B | -48 dB   |
| 6 阶巴特沃斯 |   2.2B | -72 dB   |

<img src="assets/spectrum-overview.svg" alt="时频对照" width="48%"> <img src="assets/sampling-aliasing.svg" alt="采样混叠" width="48%">
"@

# 4. Multi-thousand-block technical benchmark note (~2,100 blocks with equations, tables, and diagrams)
$sb = New-Object System.Text.StringBuilder
[void]$sb.Append("# 长篇信号处理与数值分析手册`n`n")
[void]$sb.Append("本手册汇总离散时间傅里叶分析、窗函数谱估计、多速率滤波器组与快速卷积的推导、参数表与架构流程，共两千余个排版块，用于验证长文档虚拟化排版与平滑滚动。`n`n")
for ($s = 1; $s -le 300; $s++) {
    $tag = $s
    [void]$sb.Append("## 第 $s 节 · 多速率谱估计与误差界 (Section $s)`n`n")
    [void]$sb.Append("在第 $s 组子带分解中，设输入序列 `$x[n] \in \ell^2(\mathbb{Z})$` 经抗混叠核 `$h_k[n]$` 滤波并按因子 `$M=4$` 抽取。For subband index `$k = $($s % 8)$`, alias cancellation keeps reconstruction ripple below `$10^{-6}$` across the passband.`n`n")
    [void]$sb.Append("`$$`nE_{$s}(\omega) = \frac{1}{M}\sum_{m=0}^{M-1} H_k\!\left(\omega - \frac{2\pi m}{M}\right) X\!\left(\omega - \frac{2\pi m}{M}\right) \tag{$tag}`n`$$`n`n")
    if ($s % 3 -eq 1) {
        $snr1 = 52 + ($s % 25)
        $snr2 = 74 + ($s % 20)
        [void]$sb.Append("| 子带通道 | 抽头长度 `$L$` | 主瓣带宽 | 阻带抑制 (dB) | 重构误差范数 |`n")
        [void]$sb.Append("|---|---:|---|---:|---|`n")
        [void]$sb.Append("| 通道 A-$s | 64 | `$2\pi / 64$` | -$snr1.4 | `$\|e\|_2 \le 1.8\times 10^{-4}$` |`n")
        [void]$sb.Append("| 通道 B-$s | 128 | `$2\pi / 128$` | -$snr2.8 | `$\|e\|_2 \le 2.4\times 10^{-6}$` |`n`n")
    }
    if ($s % 15 -eq 1) {
        [void]$sb.Append("``````mermaid`nflowchart LR`n    X$s[`"输入序列 x[n]`"] --> H$s[`"多相滤波 H_$s(z)`"]`n    H$s --> D$s[`"M 倍抽取`"]`n    D$s --> F$s[`"FFT 谱估计`"]`n```````n`n")
    }
    [void]$sb.Append("结合 Parseval 能量关系 `$\sum_n |x[n]|^2 = \frac{1}{2\pi}\int_{-\pi}^{\pi} |X(e^{i\omega})|^2 d\omega$`，该子带在高频段的群延迟波动不超过 `$0.05$` 个采样周期。`n`n")
}
Write-Lf (Join-Path $sec02 "长篇信号处理手册.md") $sb.ToString()

# Add cross-references from 卷积定理.md and 采样与图表.md so 频谱估计与窗函数.md has live backlink badges
$convPath = Join-Path $sec02 "卷积定理.md"
$convText = [System.IO.File]::ReadAllText($convPath, $utf8)
$convExtra = "`n在实际有限长观测中，上述频域卷积直接表现为[频谱估计与窗函数](频谱估计与窗函数.md#连续频谱与能量守恒)中的[能量守恒等式](频谱估计与窗函数.md#eq-energy)。`n"
Write-Lf $convPath ($convText + $convExtra)

$sampPath = Join-Path $sec02 "采样与图表.md"
$sampText = [System.IO.File]::ReadAllText($sampPath, $utf8)
$sampExtra = "`n加窗截断后的主瓣与旁瓣定量权衡可进一步对照[频谱估计与窗函数](频谱估计与窗函数.md#连续频谱与能量守恒)与[能量守恒式 (1)](频谱估计与窗函数.md#eq-energy)。`n"
Write-Lf $sampPath ($sampText + $sampExtra)

# Update 02-理工与排版/_目录.md cleanly
Write-Lf (Join-Path $sec02 "_目录.md") @"
# 02 · 理工与排版

> 本页演示：第二组“信号处理”专题导览，涵盖数学公式、可排序表格、代码块、Mermaid 图表、`<details>` 折叠块、本地图片、属性与多格式导出。

这一组以“信号处理”为主线，集中展示行内与块级公式、表格、多语言代码、流程图／时序图／XY 图表、无边框折叠证明、脚注、YAML 属性、全文搜索与导出。

- [傅里叶分析](傅里叶分析.md)
  - [频谱估计与窗函数](频谱估计与窗函数.md)
  - [卷积定理](卷积定理.md)
  - [采样与图表](采样与图表.md)
- [双语谱分析与折叠](双语谱分析与折叠.md)
- [原位编辑与保真保存](原位编辑与保真保存.md)
- [阅读清单与导出](阅读清单与导出.md)
- [长篇信号处理手册](长篇信号处理手册.md)
"@

Write-Output "Library prepared at $lib"
