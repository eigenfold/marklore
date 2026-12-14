# Convolution Theorem

> This page shows: backlinks between notes, an explicit theorem anchor, top-level and nested `<details>` fold blocks (curtain animation, the rail in Edit mode, `Ctrl+Shift+D` and "Open by default"), and vertical bars in table formulas kept safe from the column splitter.

Starting from the previous page, [Fourier Analysis](Fourier%20Analysis.md#eq-ft), the most important structural bridge between time and frequency is the convolution theorem.

## The Main Result and Editable Fold Blocks

<a id="thm-conv"></a>
**Theorem (convolution in time is multiplication in frequency).** If $f, g \in L^1(\mathbb{R})$, their convolution $(f * g)(t) = \int_{-\infty}^{\infty} f(\tau)g(t-\tau)\,d\tau$ satisfies:

$$
\widehat{f * g}(\omega) = \hat{f}(\omega)\,\hat{g}(\omega)
$$

Open the `<details>` fold block below for the full proof (it unrolls smoothly like a curtain, and in Edit mode it keeps its borderless look with a thin rail on the left):

<details>
<summary>Show the full proof (Fubini and shift invariance)</summary>

Since $f, g \in L^1(\mathbb{R})$, the function $|f(\tau)g(t-\tau)|$ of two variables is integrable on $\mathbb{R}^2$, so Fubini's theorem lets us swap the order of integration:

$$
\begin{align}
\widehat{f * g}(\omega)
&= \int_{-\infty}^{\infty} \left(\int_{-\infty}^{\infty} f(\tau) g(t-\tau) \, d\tau\right) e^{-i\omega t} \, dt \\
&= \int_{-\infty}^{\infty} f(\tau) e^{-i\omega \tau} \left(\int_{-\infty}^{\infty} g(t-\tau) e^{-i\omega(t-\tau)} \, dt\right) d\tau \\
&= \hat{f}(\omega)\,\hat{g}(\omega)
\end{align}
$$

The dual holds in the same way: a product in time gives $\widehat{f\cdot g}(\omega) = \frac{1}{2\pi}(\hat{f} * \hat{g})(\omega)$. Together with [Parseval's identity](Fourier%20Analysis.md#eq-parseval) this shows how a window widens the main lobe.

</details>

Fold blocks are just as easy to work with in **Edit mode (`Ctrl+2`)**:

- Select a few paragraphs and press `Ctrl+Shift+D` (or use **Fold block** in the toolbar or the right-click menu) to wrap them in `<details>`; typing `<details>` on an empty line and pressing `Enter` creates one as well.
- Right-click inside a fold block to switch **Open by default** (the HTML `open` attribute), or choose **Remove fold** to put its paragraphs back into the note.

## Step-by-Step Exercise (Folds Inside a List)

When working through a derivation or reviewing a long list, you can put the hint for each step in a `<details>` fold block inside the list item:

1. First check that the convolution is absolutely integrable in $L^1$.

   <details>
   <summary>Hint: Young's convolution inequality</summary>

   Shift invariance gives $\|f * g\|_1 \le \|f\|_1 \|g\|_1$, so $f * g$ is defined almost everywhere and belongs to $L^1(\mathbb{R})$.

   </details>

2. Then use the linear phase delay property to write the spectrum of the time shift $u = t - \tau$.

   <details>
   <summary>Hint: a shift in time is a phase shift in frequency</summary>

   Let $h_\tau(t) = g(t - \tau)$; then $\hat{h}_\tau(\omega) = e^{-i\omega\tau}\hat{g}(\omega)$, which is exactly why the exponential splits into $e^{-i\omega\tau}e^{-i\omega(t-\tau)}$.

   </details>

3. Finally, combine this result with a finite window to see the trade-off between spectral resolution and leakage.

## Common Properties and Inequalities

Formulas in `$…$` inside table cells can use the vertical bars of absolute values and norms directly (such as `$|x|$`, `$\|f\|_1$` and `$\langle f, g\rangle$`) without them being taken as column separators:

| Property | Condition or expression in time | Frequency / norm relation |
|---|---|---|
| Young's inequality | $f, g \in L^1(\mathbb{R})$ | $\Vert f * g\Vert_1 \le \Vert f\Vert_1 \Vert g\Vert_1$ |
| Divisibility notation | Integer indices with $a \mid b$ and $N = kb$ | Periodic sampling intervals stay orthogonal |
| Energy bound | Absolute value modulation $|f(t)|$ | $\Vert\hat{f}\Vert_\infty \le \Vert f\Vert_1$ |

## Try it

1. Click the summary of the top-level `<details>`, "Show the full proof (Fubini and shift invariance)", to watch the curtain animation and the formula layout, then click it again to close.
2. Open the `<details>` hints inside items 1 and 2 of the numbered list in turn, and check that the list numbers and indents stay aligned.
3. Switch to Edit mode (`Ctrl+2`) and click the text inside a fold block to edit it, then right-click the fold block to find **Open by default** and **Remove fold** (`Ctrl+Shift+D`), and finally press `Ctrl+Z` to restore it.
4. Look at the backlink count next to the `thm-conv` theorem on this page (it comes from "Links and Backlinks"); hover to jump to the source note, then press `Alt+←` to come back.
