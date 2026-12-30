// Operation(s), bytes before selection, selection, bytes after it, input,
// and which fold and code card carry the reader's settings before and after.
// The two move rows name the old and new top-level container of the code.
{
    const ONE: &str = "<details><summary>S</summary><p>body</p></details><pre><code>x</code></pre>";
    const HEAD: &str = "<div>\n<p>keep</p>";
    const TAIL: &str = "</div>\n";
    const TWIN: &str = "<details><summary>S</summary><p>body</p></details><pre><code>x</code></pre></div>\n";
    const ROWS: &[(&str, &str, &str, &str, &str, usize, Option<usize>)] = &[
        ("backspace delete cut", HEAD, ONE, TWIN, "", 1, Some(0)),
        ("type ime", HEAD, ONE, TWIN, "中", 1, Some(0)),
        ("enter", HEAD, ONE, TWIN, "\n", 1, Some(0)),
        ("insert", HEAD, "", TWIN, ONE, 0, Some(1)),
        ("rich plain own", HEAD, ONE, TAIL,
            "<p>new</p>\r\n<details><summary>S</summary><p>body</p></details><pre><code>x</code></pre>", 0, Some(0)),
        ("reload external draft memory", HEAD, ONE, TAIL, "", 0, None),
        ("source proposal", "<div>\n<p>", "keep",
            "</p><details><summary>S</summary><p>body</p></details><pre><code>x</code></pre></div>\n",
            "next", 0, Some(0)),
        ("quote", "", "```\nx\n```\n\nMid\n\n> ```\n> x\n> ```\n>\n> old\n", "",
            "> ```\n> x\n> ```\n\nMid\n\n> ```\n> x\n> ```\n>\n> new\n", 0, Some(0)),
        ("list", "", "- A\n\n  ```\n  x\n  ```\n- B\n\n  ```\n  x\n  ```\n", "",
            "- B\n\n  ```\n  x\n  ```\n- A\n\n  ```\n  x\n  ```\n", 0, Some(1)),
        ("columns", "", "<div class=\"columns\">\n<div class=\"column\" data-width=\"50%\">\n\n<details><summary>S</summary><p>body</p></details><pre><code>x</code></pre>\n\n</div>\n<div class=\"column\" data-width=\"50%\">\n\nR\n\n</div>\n</div>", "", "", 0, Some(0)),
        ("table", HEAD, ONE, "</div>\n\n| H |\n| --- |\n| a |\n", "", 0, Some(0)),
        ("image", HEAD, ONE, "</div>\n\n![A](a.png)\n", "", 0, Some(0)),
        ("code", "a", "b", "c", "X\r\n中\rY", 0, Some(0)),
        ("source proposal", "<div>\n",
            "<details><summary>A</summary><pre><code>same</code></pre></details>\n<details><summary>B</summary><pre><code>same</code></pre></details>",
            "\n</div>\n",
            "<details><summary>B</summary><pre><code>same</code></pre></details>\n<details><summary>A</summary><pre><code>same</code></pre></details>",
            1, Some(0)),
        ("source proposal", "<div>\n<ul>\n",
            "<li><p>A</p><details><summary>S</summary><p>a</p></details><pre><code>same</code></pre></li>\n<li><p>B</p><details><summary>S</summary><p>a</p></details><pre><code>same</code></pre></li>",
            "\n</ul>\n</div>\n",
            "<li><p>B</p><details><summary>S</summary><p>a</p></details><pre><code>same</code></pre></li>\n<li><p>A</p><details><summary>S</summary><p>a</p></details><pre><code>same</code></pre></li>",
            1, Some(0)),
        ("rich plain own source proposal", "<div>\n",
            "<details><summary>A</summary><p>a1</p></details><pre><code>c1</code></pre><details><summary>B</summary><p>b1</p></details>",
            "\n</div>\n",
            "<details><summary>A</summary><p>a2</p></details><pre><code>c2</code></pre><details><summary>B</summary><p>b2</p></details>",
            0, Some(0)),
    ];
    ROWS
}
