# Sampling and Charts

> This page shows: local SVG and PNG images, `Insert image` and the image box in Edit mode, sizing, alignment and side-by-side images, text and images in columns (`<div class="columns">`), animated GIFs in place, and Mermaid sequence diagrams and XY charts.

For a continuous signal to be represented without loss as a discrete sequence in a computer, the sampling rate $f_s$ must be strictly greater than twice the highest frequency $B$ in the signal (the Nyquist sampling theorem: $f_s > 2B$).

## Local SVG, PNG and Animated Images

Local vector images (SVG) are rasterized for their display size and screen scaling, so text stays sharp when you zoom; bitmaps (PNG) are kept within the width of the text column and 70% of the window height:

![Waveform in time and magnitude spectrum of a decaying cosine](assets/spectrum-overview.svg)

Before sampling, a signal must first go through an analog low-pass anti-aliasing filter. The image below (a PNG) compares how 2nd- and 4th-order Butterworth filters roll off:

![Butterworth anti-aliasing filter response](assets/filter-response.png)

In Edit mode, bring in local images with **Insert image** in the toolbar, by dropping a file, or by pasting an image from the clipboard (it is copied to `assets/` next to the note and decoded in the background). Marklore also **plays animated GIFs in place** in Read and Edit mode; an HTML export keeps the animation, and a PDF export prints the first frame (see three animated demos in [Reviewing with AI](../03-AI%20and%20Settings/Reviewing%20with%20AI.md)).

## Sizing, Alignment, Side by Side and Columns

In Edit mode, click an image to open the **image box**, where you can change its address, caption, alignment and side-by-side options, or drag the handles on either side to change its width. It is saved in Markdown as standard HTML, so other viewers keep the same layout.

### Set Width and Right Alignment

Below, the vector image is set to 75% of the column width and centered, then the filter response is set to 45% and aligned right:

<img src="assets/sampling-aliasing.svg" alt="Nyquist sampling compared with aliasing" width="75%">

<p align="right"><img src="assets/filter-response.png" alt="Filter curve aligned right" width="45%"></p>

### Two Images Side by Side, and Columns

Put two images on the same line and they are shown side by side:

<img src="assets/spectrum-overview.svg" alt="Time and frequency" width="48%"> <img src="assets/sampling-aliasing.svg" alt="Sampling and aliasing" width="48%">

Use `<div class="columns">` to put explanatory text and a figure in two columns side by side; each column supports full Markdown and formulas:

<div class="columns">
<div class="column" data-width="52%">

**Anti-aliasing design notes**

1. First settle the useful signal bandwidth $B$ and leave margin for the filter's transition band;
2. Choose $f_s \ge 2.5B$ to relax the demands on the order of the analog filter;
3. Any interference above $f_s/2$ folds back as a low-frequency artifact (the red aliasing area in the figure on the right).

</div>
<div class="column" data-width="48%">

![Nyquist aliasing sketch](assets/sampling-aliasing.svg)

</div>
</div>

## A Sequence Diagram and a Quantization SNR Chart

Besides flowcharts, Mermaid supports sequence diagrams and XY bar and line charts, whose colors follow the light or dark theme of the interface:

```mermaid
sequenceDiagram
    participant S as Sensor
    participant F as Anti-aliasing filter
    participant ADC as A/D converter
    participant DSP as Digital processor
    S->>F: Continuous analog signal f(t)
    F->>ADC: Band-limited signal (f <= B)
    Note over ADC: Sample and quantize every T = 1/fs
    ADC->>DSP: Discrete sequence x[n]
    DSP-->>S: Closed-loop control feedback
```

For an $N$-bit uniform quantizer, the signal-to-noise ratio of an ideal full-scale sine wave is about $\mathrm{SNR} \approx 6.02N + 1.76\text{ dB}$:

```mermaid
xychart-beta
    title "Ideal quantization SNR (6.02N + 1.76 dB)"
    x-axis ["4 bit", "8 bit", "12 bit", "16 bit", "20 bit", "24 bit"]
    y-axis "SNR (dB)" 0 --> 150
    bar [25.8, 49.9, 74.0, 98.1, 122.2, 146.2]
    line [25.8, 49.9, 74.0, 98.1, 122.2, 146.2]
```

## Try it

1. Press `Ctrl++` and `Ctrl+-` to zoom the page in and out, and check that `spectrum-overview.svg` stays sharp at high zoom.
2. Switch to Edit mode (`Ctrl+2`), click the left image of the side-by-side pair to open the image box, drag the handles on either side or change the layout options (press `Ctrl+Z` afterwards to undo), and note the **Insert image** button in the toolbar.
3. Hover over the top right of either Mermaid diagram, click the enlarge button to open the full-screen viewer, zoom to 200% with the scroll wheel and drag to pan, then press `0` to reset and `Esc` to leave.
4. Switch the light/dark theme at the top right of the toolbar and check that both Mermaid diagrams follow the text onto the dark background.
