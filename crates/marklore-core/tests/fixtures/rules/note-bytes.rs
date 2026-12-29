// File, bytes, and expected text (disk, search, AI). None means refusal.
{
    let cases: &[(&str, &[u8], Option<(&str, &str, &str)>)] = &[
        ("plain.md", b"# Plan\nbody", Some(("# Plan\nbody", "# Plan\nbody", "# Plan\nbody"))),
        ("bom.md", b"\xef\xbb\xbf# Plan\n", Some(("\u{feff}# Plan\n", "# Plan\n", "# Plan\n"))),
        ("crlf.md", b"# Plan\r\nbody\r\n", Some(("# Plan\r\nbody\r\n", "# Plan\r\nbody\r\n", "# Plan\nbody\n"))),
        ("mixed.md", b"a\r\nb\nc\rd", Some(("a\r\nb\nc\rd", "a\r\nb\nc\rd", "a\nb\nc\nd"))),
        ("nul-mid.md", b"hello\0world", None),
        ("nul-end.md", b"hello\0", None),
        ("utf16le-bom.md", b"\xff\xfea\0b\0", None),
        ("utf16be-bom.md", b"\xfe\xff\0a\0b", None),
        ("utf16le-nobom.md", b"a\0b\0", None),
        ("broken.md", b"ok\xffbad", None),
        ("partial.md", b"# Plan\n\xf0\x9f", None),
        ("empty.md", b"", Some(("", "", ""))),
        ("bom-only.md", b"\xef\xbb\xbf", Some(("\u{feff}", "", ""))),
    ];
    cases
}
