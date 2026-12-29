# Fourier Analysis

> This page shows: inline and display formulas (`align`, `\tag`, formula anchors and references), a sortable table (with formulas and local SVG icons), syntax highlighting with wrap and copy, a Mermaid flowchart, footnotes and `Ctrl+Alt+F`.

Fourier analysis breaks a signal in time into complex exponentials of different frequencies. It is the common basis of spectrum analysis and filter design.

## Definition of the Fourier Transform

For an absolutely integrable signal $f(t) \in L^1(\mathbb{R})$, the continuous Fourier transform is defined as[^1]:

<a id="eq-ft"></a>

$$
\hat{f}(\omega) = \int_{-\infty}^{\infty} f(t) e^{-i \omega t} \, dt \tag{1}
$$

| Symbol | Meaning |
|---|---|
| $t$ | Time |
| $\omega$ | Angular frequency |
| $\hat{f}(\omega)$ | Spectrum |

The inverse transform takes the spectrum back to the signal in time, $f(t) = \frac{1}{2\pi} \int_{-\infty}^{\infty} \hat{f}(\omega) e^{i\omega t}\, d\omega$. For derivations over several steps, use `\begin{align}…\end{align}` to line up the equals signs, and `\tag` with `<a id>` to give key equations a place you can link to:

<a id="eq-parseval"></a>

$$
\begin{align}
\int_{-\infty}^{\infty} |f(t)|^2 \, dt &= \frac{1}{2\pi} \int_{-\infty}^{\infty} |\hat{f}(\omega)|^2 \, d\omega \tag{2} \\
\|f\|_2^2 &= \frac{1}{2\pi} \|\hat{f}\|_2^2
\end{align}
$$

From [equation (1)](#eq-ft) and [equation (2)](#eq-parseval) (Parseval's identity), the total energy of a signal is the same before and after the transform. For how a product in time relates to a convolution in frequency, see the subpage [Convolution Theorem](Convolution%20Theorem.md#thm-conv). In Edit mode, press `Ctrl+Alt+F` at any time to insert a new footnote at the cursor and jump to it.

---

## Window Functions Compared

A real measurement can only take a finite number $N$ of samples. Cutting the signal short is the same as multiplying it by a window function $w[n]$, which causes **spectral leakage**. Click the sort icon at the right of a column header to sort by any column, up or down (formulas and small local SVG images in cells sort too):

| Window | Shape | Main lobe width | Side lobe level (dB) | Energy norm |
|---|---|---|---:|---|
| Rectangular | ![Rectangular window](assets/window-icon-rect.svg) | $4\pi / N$ | -13 | $\Vert w\Vert_2 = \sqrt{N}$ |
| Hann | ![Hann window](assets/window-icon-hann.svg) | $8\pi / N$ | -31 | $\Vert w\Vert_2 = \sqrt{3N/8}$ |
| Blackman | Very low side lobes | $12\pi / N$ | -58 | $|W(\omega)|$ falls off fast |

## Code and the Processing Pipeline

The flowchart below shows the standard steps of estimating a discrete spectrum[^2]:

```mermaid
flowchart LR
    A["Continuous signal f(t)"] --> B["Anti-aliasing and sampling"]
    B --> C["Window w[n] against leakage"]
    C --> D["FFT gives X[k]"]
    D --> E["Power spectrum |X[k]|^2"]
```

Here are reference implementations of the discrete Fourier transform in Python and Rust (with a long comment and parameter list, to try the code block toolbar's **Wrap** and **Copy** buttons):

```python
import math

def dft_magnitude(samples: list[float]) -> list[float]:
    n = len(samples)
    # Returns the magnitude spectrum |X[k]| for each frequency index k=0..N-1, ready to compare against an FFT result to check its accuracy
    spectrum = []
    for k in range(n):
        re = sum(samples[t] * math.cos(2.0 * math.pi * k * t / n) for t in range(n))
        im = -sum(samples[t] * math.sin(2.0 * math.pi * k * t / n) for t in range(n))
        spectrum.append(math.hypot(re, im))
    return spectrum
```

```rust
pub fn dft_power(samples: &[f64]) -> Vec<f64> {
    let n = samples.len();
    (0..n).map(|k| {
        let (re, im) = samples.iter().enumerate().fold((0.0, 0.0), |(r, i), (t, &x)| {
            let angle = 2.0 * std::f64::consts::PI * (k * t) as f64 / n as f64;
            (r + x * angle.cos(), i - x * angle.sin())
        });
        re * re + im * im
    }).collect()
}
```

The change from a rectangular to a Hann window is shown as a diff, with added and removed lines colored:

```diff
- window = [1.0 for _ in range(n)]
+ window = [0.5 * (1.0 - math.cos(2.0 * math.pi * i / (n - 1))) for i in range(n)]
  weighted = [x * w for x, w in zip(samples, window)]
```

## Try it

1. Hover over the backlink count badge next to "Definition of the Fourier Transform" or the page title to see the linking sentences from the subpage and from the "Links and Backlinks" note.
2. Click the [equation (1)](#eq-ft) and [equation (2)](#eq-parseval) links and check that the page scrolls smoothly to each anchor, then press `Alt+←` to go back.
3. Hover over a header of the "Window Functions Compared" table (such as "Side lobe level (dB)") and click the sort button to switch between ascending and descending.
4. Click **Wrap** at the top right of the Python code block to wrap the long comment, then click **Copy** and paste into another editor to check that only the code was copied.
5. Move the pointer over the Mermaid flowchart and click the enlarge button at its top right, then zoom with the scroll wheel in the full-screen viewer. Then switch to Edit mode and press `Ctrl+Alt+F` to insert a temporary footnote (press `Ctrl+Z` afterwards to undo it).

[^1]: If frequency $f = \omega / (2\pi)$ is used as the variable instead, the inverse transform has the coefficient $1$, with no extra factor of $1/(2\pi)$.
[^2]: In practice only the first $N/2 + 1$ one-sided frequency bins are kept, and the power of every bin other than DC and Nyquist is doubled.
