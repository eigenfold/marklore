// Copyright (c) 2026 s1dashu (quiet-md, MIT License)
// Copy-adapted from quiet-md/src/highlight.rs and quiet-md/crates/core/src/lang.rs,
// mapped to Electron `src/code-blocks.css` token colours and `src/highlighting.js`
// language aliases.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

//! Code block syntax colouring: a small lexer for common languages adapted
//! from Quiet.md (`src/highlight.rs`) and coloured with Electron's
//! `src/code-blocks.css` dark-card palette. Unknown languages and Plain Text
//! stay uncoloured.

use std::ops::Range;

use crate::textblock::CodeSpan;
use crate::theme::code_highlight;

/// Resolves a code-fence language or alias (`src/highlighting.js` and
/// `quiet-md/crates/core/src/lang.rs`) to a canonical language name, or `None`
/// for plain text / unknown languages.
pub fn canonical_lang(lang: Option<&str>) -> Option<&'static str> {
    let raw = lang?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "rust" | "rs" => Some("Rust"),
        "js" | "jsx" | "mjs" | "cjs" | "javascript" => Some("JavaScript"),
        "ts" | "tsx" | "mts" | "cts" | "typescript" => Some("TypeScript"),
        "coffeescript" | "coffee" => Some("CoffeeScript"),
        "json" | "jsonc" => Some("JSON"),
        "py" | "python" => Some("Python"),
        "go" | "golang" => Some("Go"),
        "c" | "h" => Some("C"),
        "c++" | "cpp" | "cc" | "hh" | "cxx" | "hpp" => Some("C++"),
        "c#" | "csharp" | "cs" => Some("C#"),
        "java" | "jsp" => Some("Java"),
        "kotlin" | "kt" => Some("Kotlin"),
        "objective-c" | "objectivec" | "objc" | "oc" | "mm" => Some("Objective-C"),
        "swift" => Some("Swift"),
        "dart" => Some("Dart"),
        "scala" => Some("Scala"),
        "groovy" => Some("Groovy"),
        "d" => Some("D"),
        "apex" => Some("Apex"),
        "solidity" | "sol" => Some("Solidity"),
        "glsl" => Some("OpenGL Shading Language"),
        "protobuf" | "proto" => Some("ProtoBuf"),
        "thrift" => Some("Thrift"),
        "php" => Some("PHP"),
        "sh" | "bash" | "zsh" | "shell" | "ash" | "csh" | "tcsh" => Some("Bash"),
        "powershell" | "ps1" | "ps" => Some("PowerShell"),
        "dockerfile" | "docker" => Some("Dockerfile"),
        "makefile" | "make" | "mk" | "mak" => Some("Makefile"),
        "cmake" => Some("CMake"),
        "nginx" => Some("Nginx"),
        "apache" => Some("Apache"),
        "perl" | "pl" | "pm" => Some("Perl"),
        "sql" => Some("SQL"),
        "ruby" | "rb" => Some("Ruby"),
        "lua" => Some("Lua"),
        "yaml" | "yml" => Some("YAML"),
        "toml" | "ini" => Some("TOML"),
        "properties" => Some("Properties"),
        "html" | "htm" | "xhtml" => Some("HTML"),
        "xml" | "svg" => Some("XML"),
        "htmlbars" => Some("HTMLBars"),
        "django" | "jinja" => Some("Django"),
        "css" => Some("CSS"),
        "scss" | "less" => Some("SCSS"),
        "diff" | "patch" => Some("Diff"),
        "md" | "markdown" => Some("Markdown"),
        "r" => Some("R"),
        "julia" | "jl" => Some("Julia"),
        "matlab" => Some("MATLAB"),
        "haskell" | "hs" => Some("Haskell"),
        "erlang" | "erl" => Some("Erlang"),
        "elixir" | "ex" => Some("Elixir"),
        "lisp" => Some("Lisp"),
        "scheme" | "scm" => Some("Scheme"),
        "fortran" | "f90" | "f95" => Some("Fortran"),
        "sas" => Some("SAS"),
        "vbscript" | "vbs" => Some("VBScript"),
        "vb" | "visualbasic" => Some("Visual Basic"),
        "delphi" | "pascal" | "pas" => Some("Delphi"),
        "ada" => Some("Ada"),
        "cobol" => Some("COBOL"),
        "prolog" => Some("Prolog"),
        "vhdl" => Some("VHDL"),
        "verilog" | "v" => Some("Verilog"),
        "graphql" => Some("GraphQL"),
        "abap" => Some("ABAP"),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tok {
    Comment,
    Meta,
    Keyword,
    Literal,
    String,
    Number,
    BuiltIn,
    Type,
    Title,
    Tag,
    Attr,
    Variable,
    DiffAdd,
    DiffDel,
    DiffHunk,
    DiffMeta,
    DiffNote,
    Heading,
}

fn style_for(t: Tok) -> (u32, bool, bool) {
    let hl = code_highlight();
    match t {
        Tok::Comment | Tok::Meta => (hl.comment, false, false),
        Tok::Keyword | Tok::Literal | Tok::Tag => (hl.keyword, false, false),
        Tok::String => (hl.string, false, false),
        Tok::Number => (hl.number, false, false),
        Tok::BuiltIn | Tok::Type | Tok::Title => (hl.function, false, false),
        Tok::Attr | Tok::Variable => (hl.attr, false, false),
        Tok::DiffAdd => (hl.diff_add, false, false),
        Tok::DiffDel => (hl.diff_del, false, false),
        Tok::DiffHunk => (hl.diff_hunk, false, false),
        Tok::DiffMeta => (hl.diff_meta, false, false),
        Tok::DiffNote => (hl.diff_meta, false, true),
        Tok::Heading => (hl.function, true, false),
    }
}

#[derive(Default)]
struct Syntax {
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static str,
    keywords: &'static [&'static str],
    literals: &'static [&'static str],
    builtins: &'static [&'static str],
    types: &'static [&'static str],
    /// Keywords whose following identifier is a definition name (title).
    defs: &'static [&'static str],
    /// `name!` is a macro (Rust).
    bang_macros: bool,
    /// `#[...]` / `#![...]` attributes (Rust).
    rust_attrs: bool,
    /// `$var` / `@var` style variables.
    sigil_vars: &'static str,
    /// Capitalised identifiers are types.
    caps_types: bool,
    case_insensitive: bool,
    /// Python-style `f"..."` prefixes and `"""..."""` strings.
    py_strings: bool,
    /// Python `@decorator` lines.
    py_decorators: bool,
    /// `#` only opens a comment at line start or after a separator/space.
    spaced_comments: bool,
    /// JSON `"key": ...` keys and `-123` signed numbers.
    json_keys: bool,
    signed_numbers: bool,
}

const C_LIKE_LITERALS: &[&str] = &[
    "true", "false", "null", "nullptr", "NULL", "undefined", "nil", "None", "True", "False",
];

fn syntax(lang: &str) -> Option<Syntax> {
    let s = match lang {
        "Rust" => Syntax {
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: "\"'",
            keywords: &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod",
                "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct",
                "super", "trait", "type", "unsafe", "use", "where", "while", "union",
                "macro_rules",
            ],
            literals: &["true", "false"],
            builtins: &["Some", "None", "Ok", "Err"],
            types: &[
                "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128",
                "usize", "f32", "f64", "str", "char", "bool", "Box", "Option", "Result", "String",
                "Vec", "Rc", "Arc",
            ],
            defs: &["fn", "struct", "enum", "trait", "mod", "type", "union"],
            bang_macros: true,
            rust_attrs: true,
            caps_types: true,
            ..Default::default()
        },
        "JSON" => Syntax {
            line_comments: &["//"],
            quotes: "\"",
            literals: &["true", "false", "null"],
            json_keys: true,
            signed_numbers: true,
            ..Default::default()
        },
        "JavaScript" | "TypeScript" | "CoffeeScript" => Syntax {
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: "\"'`",
            keywords: &[
                "as", "async", "await", "break", "case", "catch", "class", "const", "continue",
                "debugger", "default", "delete", "do", "else", "enum", "export", "extends",
                "finally", "for", "from", "function", "get", "if", "implements", "import", "in",
                "instanceof", "interface", "let", "new", "of", "private", "protected", "public",
                "readonly", "return", "set", "static", "super", "switch", "this", "throw", "try",
                "type", "typeof", "var", "void", "while", "with", "yield", "declare", "namespace",
                "abstract", "keyof",
            ],
            literals: &["true", "false", "null", "undefined", "NaN", "Infinity"],
            builtins: &[
                "console", "window", "document", "Math", "JSON", "Promise", "Object", "Array",
                "String", "Number", "Boolean", "Symbol", "Map", "Set", "Date", "Error", "RegExp",
                "require", "module", "exports", "parseInt", "parseFloat",
            ],
            types: &["string", "number", "boolean", "any", "unknown", "never", "object", "bigint"],
            defs: &["function", "class", "interface"],
            ..Default::default()
        },
        "Python" => Syntax {
            line_comments: &["#"],
            quotes: "\"'",
            keywords: &[
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def",
                "del", "elif", "else", "except", "finally", "for", "from", "global", "if",
                "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise",
                "return", "try", "while", "with", "yield", "match", "case",
            ],
            literals: &["True", "False", "None"],
            builtins: &[
                "print", "len", "range", "int", "str", "float", "list", "dict", "set", "tuple",
                "open", "super", "isinstance", "enumerate", "zip", "map", "filter", "sorted",
                "sum", "min", "max", "abs", "type", "object", "self",
            ],
            defs: &["def", "class"],
            py_strings: true,
            py_decorators: true,
            ..Default::default()
        },
        "Go" => Syntax {
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: "\"'`",
            keywords: &[
                "break", "case", "chan", "const", "continue", "default", "defer", "else",
                "fallthrough", "for", "func", "go", "goto", "if", "import", "interface", "map",
                "package", "range", "return", "select", "struct", "switch", "type", "var",
            ],
            literals: &["true", "false", "nil", "iota"],
            builtins: &[
                "append", "cap", "close", "copy", "delete", "len", "make", "new", "panic",
                "print", "println", "recover",
            ],
            types: &[
                "bool", "byte", "error", "float32", "float64", "int", "int8", "int16", "int32",
                "int64", "rune", "string", "uint", "uint8", "uint16", "uint32", "uint64",
                "uintptr", "any",
            ],
            defs: &["func"],
            ..Default::default()
        },
        "Java"
        | "Kotlin"
        | "C#"
        | "C"
        | "C++"
        | "Objective-C"
        | "Swift"
        | "Dart"
        | "Scala"
        | "Groovy"
        | "D"
        | "Apex"
        | "Solidity"
        | "OpenGL Shading Language"
        | "ProtoBuf"
        | "Thrift"
        | "PHP" => Syntax {
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: "\"'",
            keywords: &[
                "abstract", "auto", "break", "case", "catch", "class", "const", "continue",
                "default", "delete", "do", "else", "enum", "explicit", "export", "extends",
                "extern", "final", "finally", "for", "fun", "func", "function", "goto", "if",
                "implements", "import", "include", "inline", "interface", "internal", "let",
                "namespace", "new", "object", "operator", "override", "package", "private",
                "protected", "public", "return", "sealed", "sizeof", "static", "struct",
                "switch", "template", "this", "throw", "throws", "try", "typedef", "typename",
                "union", "using", "val", "var", "virtual", "volatile", "while", "when", "yield",
                "async", "await", "guard", "in", "is", "as", "self", "super", "message",
                "service", "rpc", "returns", "contract", "pragma", "echo",
            ],
            literals: C_LIKE_LITERALS,
            types: &[
                "int", "long", "short", "char", "float", "double", "void", "bool", "boolean",
                "byte", "unsigned", "signed", "string", "String", "Int", "Double", "Float",
                "Bool", "Unit", "size_t", "uint8_t", "uint32_t", "int32_t", "int64_t", "uint64_t",
                "vec2", "vec3", "vec4", "mat4", "int32", "int64", "uint32", "uint64",
            ],
            defs: &[
                "class", "struct", "interface", "enum", "fun", "func", "function", "message",
                "service", "contract",
            ],
            sigil_vars: if lang == "PHP" { "$" } else { "" },
            ..Default::default()
        },
        "Bash" | "Shell" | "PowerShell" | "Dockerfile" | "Makefile" | "CMake" | "Nginx"
        | "Apache" | "Perl" => Syntax {
            line_comments: &["#"],
            quotes: "\"'",
            keywords: &[
                "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done",
                "case", "esac", "in", "function", "return", "local", "export", "readonly",
                "exit", "select", "time", "FROM", "RUN", "CMD", "COPY", "ADD", "ENV", "ARG",
                "WORKDIR", "EXPOSE", "ENTRYPOINT", "USER", "VOLUME", "LABEL", "sub", "my", "use",
            ],
            literals: &["true", "false"],
            builtins: &[
                "echo", "cd", "ls", "cat", "grep", "sed", "awk", "rm", "cp", "mv", "mkdir",
                "source", "set", "unset", "printf", "read", "sudo", "chmod", "chown", "git",
                "npm", "curl",
            ],
            sigil_vars: "$",
            spaced_comments: matches!(lang, "Bash" | "Shell"),
            ..Default::default()
        },
        "SQL" => Syntax {
            line_comments: &["--"],
            block_comment: Some(("/*", "*/")),
            quotes: "'\"`",
            keywords: &[
                "select", "from", "where", "and", "or", "not", "insert", "into", "values",
                "update", "set", "delete", "create", "table", "drop", "alter", "add", "index",
                "join", "left", "right", "inner", "outer", "on", "group", "by", "order",
                "having", "limit", "offset", "as", "distinct", "union", "all", "case", "when",
                "then", "else", "end", "in", "is", "like", "between", "exists", "primary",
                "key", "foreign", "references", "default", "asc", "desc", "with",
            ],
            literals: &["null", "true", "false"],
            builtins: &["count", "sum", "avg", "min", "max", "coalesce", "now", "concat"],
            types: &[
                "int", "integer", "varchar", "text", "char", "date", "datetime", "timestamp",
                "boolean", "decimal", "float", "bigint",
            ],
            case_insensitive: true,
            ..Default::default()
        },
        "Ruby" => Syntax {
            line_comments: &["#"],
            quotes: "\"'",
            keywords: &[
                "alias", "and", "begin", "break", "case", "class", "def", "defined?", "do",
                "else", "elsif", "end", "ensure", "for", "if", "in", "module", "next", "not",
                "or", "redo", "rescue", "retry", "return", "self", "super", "then", "undef",
                "unless", "until", "when", "while", "yield", "require", "attr_accessor",
            ],
            literals: &["true", "false", "nil"],
            builtins: &["puts", "print", "p"],
            defs: &["def", "class", "module"],
            sigil_vars: "@$",
            caps_types: true,
            ..Default::default()
        },
        "Lua" => Syntax {
            line_comments: &["--"],
            quotes: "\"'",
            keywords: &[
                "and", "break", "do", "else", "elseif", "end", "for", "function", "goto", "if",
                "in", "local", "not", "or", "repeat", "return", "then", "until", "while",
            ],
            literals: &["true", "false", "nil"],
            builtins: &[
                "print", "pairs", "ipairs", "require", "table", "string", "math", "type",
                "tostring", "tonumber",
            ],
            defs: &["function"],
            ..Default::default()
        },
        "YAML" | "TOML" | "Properties" => Syntax {
            line_comments: &["#"],
            quotes: "\"'",
            literals: &["true", "false", "null", "yes", "no", "~"],
            spaced_comments: lang == "YAML",
            ..Default::default()
        },
        "R" | "Julia" | "MATLAB" | "Haskell" | "Erlang" | "Elixir" | "Lisp" | "Scheme"
        | "Fortran" | "SAS" | "VBScript" | "Visual Basic" | "Delphi" | "Ada" | "COBOL"
        | "Prolog" | "VHDL" | "Verilog" | "GraphQL" | "ABAP" => Syntax {
            line_comments: match lang {
                "MATLAB" | "Erlang" | "Prolog" => &["%"],
                "Haskell" | "Ada" | "VHDL" => &["--"],
                "Lisp" | "Scheme" => &[";"],
                "Fortran" => &["!"],
                "VBScript" | "Visual Basic" => &["'"],
                "Verilog" | "Delphi" => &["//"],
                _ => &["#"],
            },
            quotes: "\"",
            keywords: &[
                "function", "end", "if", "else", "elseif", "for", "while", "return", "in", "do",
                "then", "module", "let", "where", "case", "of", "import", "begin", "procedure",
                "program", "var", "const", "type", "query", "mutation", "fragment", "Dim", "Sub",
                "Function", "End", "If", "Then", "Else", "For", "Next", "entity", "architecture",
                "signal", "process", "always", "assign", "wire", "reg", "input", "output",
                "define", "lambda",
            ],
            literals: &[
                "true", "false", "TRUE", "FALSE", "NULL", "nothing", "Nothing", "nil", "#t", "#f",
            ],
            ..Default::default()
        },
        _ => return None,
    };
    Some(s)
}

fn is_ident_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_'
}

fn is_ident(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn hljs_class(t: Tok) -> &'static str {
    match t {
        Tok::Comment | Tok::Meta | Tok::DiffMeta | Tok::DiffNote => "hljs-comment",
        Tok::Keyword | Tok::Tag => "hljs-keyword",
        Tok::Literal => "hljs-literal",
        Tok::String => "hljs-string",
        Tok::DiffAdd => "hljs-addition",
        Tok::Number => "hljs-number",
        Tok::BuiltIn | Tok::Type => "hljs-built_in",
        Tok::Title | Tok::Heading => "hljs-title",
        Tok::Attr | Tok::DiffHunk => "hljs-attr",
        Tok::Variable => "hljs-variable",
        Tok::DiffDel => "hljs-deletion",
    }
}

pub fn spans(lang: &str, text: &str) -> Vec<CodeSpan> {
    let raw = raw_tokens(lang, text);
    let mut out: Vec<CodeSpan> = Vec::with_capacity(raw.len());
    for (range, tok) in raw {
        let (color, bold, italic) = style_for(tok);
        if let Some(last) = out.last_mut() {
            if last.range.end == range.start
                && last.color == color
                && last.bold == bold
                && last.italic == italic
            {
                last.range.end = range.end;
                continue;
            }
        }
        out.push(CodeSpan { range, color, bold, italic });
    }
    out
}

/// Highlights `text` into HTML `<span class="hljs-...">` fragments matching Electron's
/// `export.css` token classes, or `None` when `lang` has no grammar.
pub fn highlight_to_html(lang: &str, text: &str) -> Option<String> {
    let canonical = canonical_lang(Some(lang))?;
    let tokens = raw_tokens(canonical, text);
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    for (range, tok) in tokens {
        if range.start > pos {
            out.push_str(&marklore_core::export::escape_html(&text[pos..range.start]));
        }
        let cls = hljs_class(tok);
        out.push_str("<span class=\"");
        out.push_str(cls);
        out.push_str("\">");
        out.push_str(&marklore_core::export::escape_html(&text[range.clone()]));
        out.push_str("</span>");
        pos = range.end;
    }
    if pos < text.len() {
        out.push_str(&marklore_core::export::escape_html(&text[pos..]));
    }
    Some(out)
}

fn raw_tokens(lang: &str, text: &str) -> Vec<(Range<usize>, Tok)> {
    match lang {
        "HTML" | "XML" | "HTMLBars" | "Django" => markup(text),
        "CSS" | "SCSS" => css(text),
        "Diff" => diff(text),
        "Markdown" => markdown(text),
        _ => match syntax(lang) {
            Some(s) => code(&s, text),
            None => Vec::new(),
        },
    }
}

fn push(out: &mut Vec<(Range<usize>, Tok)>, text: &str, range: Range<usize>, tok: Tok) {
    if range.start >= range.end
        || range.end > text.len()
        || !text.is_char_boundary(range.start)
        || !text.is_char_boundary(range.end)
    {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.0.end == range.start && last.1 == tok {
            last.0.end = range.end;
            return;
        }
        if range.start < last.0.end {
            return;
        }
    }
    out.push((range, tok));
}

/// End of a quoted string starting at `i` (handles backslash escapes;
/// unterminated single/double-quoted strings run to the end of the line).
fn string_end(text: &str, i: usize, q: char) -> usize {
    let mut esc = false;
    for (k, ch) in text[i + q.len_utf8()..].char_indices() {
        let at = i + q.len_utf8() + k;
        if esc {
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == q {
            return at + ch.len_utf8();
        } else if ch == '\n' && q != '`' {
            return at;
        }
    }
    text.len()
}

/// End of a Python triple-quoted string starting at `i` (supports backslash escapes).
fn triple_string_end(text: &str, i: usize, q: char) -> usize {
    let mut j = i + 3;
    let bytes = text.as_bytes();
    let qb = q as u8;
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            j += 1;
            if j < bytes.len() {
                j += text[j..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if j + 2 < bytes.len() && bytes[j] == qb && bytes[j + 1] == qb && bytes[j + 2] == qb {
            return j + 3;
        }
        j += text[j..].chars().next().map_or(1, char::len_utf8);
    }
    text.len()
}

fn number_end(text: &str, i: usize) -> usize {
    let b = text.as_bytes();
    let mut j = i;
    if b[j] == b'0'
        && j + 1 < b.len()
        && matches!(b[j + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
    {
        j += 2;
    }
    while j < b.len()
        && (b[j].is_ascii_alphanumeric()
            || b[j] == b'_'
            || (b[j] == b'.' && j + 1 < b.len() && b[j + 1].is_ascii_digit()))
    {
        j += 1;
    }
    j
}

fn spaced_comment_ok(text: &str, i: usize) -> bool {
    i == 0
        || matches!(
            text.as_bytes()[i - 1],
            b' ' | b'\t' | b'\n' | b'\r' | b';' | b'(' | b'&' | b'|'
        )
}

fn code(s: &Syntax, text: &str) -> Vec<(Range<usize>, Tok)> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut prev_word: Option<&str> = None;
    let has = |list: &[&str], w: &str| {
        if s.case_insensitive {
            list.iter().any(|k| k.eq_ignore_ascii_case(w))
        } else {
            list.contains(&w)
        }
    };
    while i < text.len() {
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();
        if s.line_comments.iter().any(|lc| {
            rest.starts_with(lc) && (!s.spaced_comments || *lc != "#" || spaced_comment_ok(text, i))
        }) {
            let end = rest.find('\n').map_or(text.len(), |k| i + k);
            push(&mut out, text, i..end, Tok::Comment);
            i = end;
            prev_word = None;
            continue;
        }
        if let Some((open, close)) = s.block_comment
            && rest.starts_with(open)
        {
            let end = rest[open.len()..]
                .find(close)
                .map_or(text.len(), |k| i + open.len() + k + close.len());
            push(&mut out, text, i..end, Tok::Comment);
            i = end;
            prev_word = None;
            continue;
        }
        if s.rust_attrs
            && ch == '#'
            && (rest[1..].starts_with('[') || rest[1..].starts_with('!'))
        {
            let end = rest.find('\n').map_or(text.len(), |k| i + k);
            push(&mut out, text, i..end, Tok::Meta);
            i = end;
            prev_word = None;
            continue;
        }
        if s.py_decorators && ch == '@' {
            let mut j = i + 1;
            while let Some(c2) = text[j..].chars().next().filter(|c| is_ident(*c) || *c == '.') {
                j += c2.len_utf8();
            }
            push(&mut out, text, i..j, Tok::Meta);
            i = j;
            continue;
        }
        if s.py_strings && s.quotes.contains(ch) {
            let triple = [ch; 3];
            let mut chars = rest.chars();
            if chars.next() == Some(triple[0])
                && chars.next() == Some(triple[1])
                && chars.next() == Some(triple[2])
            {
                let end = triple_string_end(text, i, ch);
                push(&mut out, text, i..end, Tok::String);
                i = end;
                prev_word = None;
                continue;
            }
        }
        if s.quotes.contains(ch) {
            // Distinguish Rust char literals (`'a'`, `'\n'`) from lifetimes (`'a`).
            if ch == '\'' && s.bang_macros {
                if rest[1..].starts_with('\\') {
                    let end = string_end(text, i, '\'');
                    push(&mut out, text, i..end, Tok::String);
                    i = end;
                    prev_word = None;
                    continue;
                }
                if let Some(c1) = rest[1..].chars().next().filter(|&c| c != '\n' && c != '\'')
                    && rest[1 + c1.len_utf8()..].starts_with('\'')
                {
                    let end = i + 1 + c1.len_utf8() + 1;
                    push(&mut out, text, i..end, Tok::String);
                    i = end;
                    prev_word = None;
                    continue;
                }
                // Lifetime: skip the leading quote without opening a string.
                prev_word = None;
                i += 1;
                continue;
            }
            let end = string_end(text, i, ch);
            let tok = if s.json_keys
                && ch == '"'
                && text[end..].trim_start_matches([' ', '\t']).starts_with(':')
            {
                Tok::Attr
            } else {
                Tok::String
            };
            push(&mut out, text, i..end, tok);
            i = end;
            prev_word = None;
            continue;
        }
        if !s.sigil_vars.is_empty() && s.sigil_vars.contains(ch) {
            let mut j = i + ch.len_utf8();
            if text[j..].starts_with('{') {
                let line_end = text[j..].find('\n').map_or(text.len(), |k| j + k);
                j = text[j..line_end].find('}').map_or(line_end, |k| j + k + 1);
            } else {
                while let Some(c2) = text[j..].chars().next().filter(|c| is_ident(*c)) {
                    j += c2.len_utf8();
                }
            }
            if j > i + 1 {
                push(&mut out, text, i..j, Tok::Variable);
                i = j;
                continue;
            }
        }
        if s.signed_numbers && ch == '-' && rest.as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
            let end = number_end(text, i + 1);
            push(&mut out, text, i..end, Tok::Number);
            i = end;
            prev_word = None;
            continue;
        }
        if ch.is_ascii_digit() {
            let end = number_end(text, i);
            push(&mut out, text, i..end, Tok::Number);
            i = end;
            prev_word = None;
            continue;
        }
        if is_ident_start(ch) {
            let mut j = i;
            while let Some(c2) = text[j..].chars().next().filter(|c| is_ident(*c)) {
                j += c2.len_utf8();
            }
            let w = &text[i..j];
            let next = text[j..].chars().next();
            if s.py_strings
                && w.len() <= 2
                && w.chars().all(|c| "fFrRbBuU".contains(c))
                && let Some(q) = next.filter(|q| s.quotes.contains(*q))
            {
                let triple = [q; 3];
                let mut q_chars = text[j..].chars();
                let is_triple = q_chars.next() == Some(triple[0])
                    && q_chars.next() == Some(triple[1])
                    && q_chars.next() == Some(triple[2]);
                let end = if is_triple {
                    triple_string_end(text, j, q)
                } else {
                    string_end(text, j, q)
                };
                push(&mut out, text, i..end, Tok::String);
                i = end;
                prev_word = None;
                continue;
            }
            let next_non_ws = text[j..].trim_start_matches([' ', '\t']).chars().next();
            let tok = if prev_word.is_some_and(|p| has(s.defs, p)) {
                Some(Tok::Title)
            } else if s.bang_macros && next == Some('!') {
                j += 1;
                Some(Tok::BuiltIn)
            } else if has(s.keywords, w) {
                Some(Tok::Keyword)
            } else if has(s.literals, w) {
                Some(Tok::Literal)
            } else if has(s.types, w) {
                Some(Tok::Type)
            } else if has(s.builtins, w) {
                Some(Tok::BuiltIn)
            } else if s.caps_types && w.chars().next().is_some_and(|c| c.is_uppercase()) {
                Some(Tok::Type)
            } else if !s.json_keys && next_non_ws == Some('(') && s.sigil_vars != "$" {
                Some(Tok::Title)
            } else {
                None
            };
            if let Some(t) = tok {
                push(&mut out, text, i..j, t);
            }
            prev_word = Some(w);
            i = j;
            continue;
        }
        if !ch.is_whitespace() {
            prev_word = None;
        }
        i += ch.len_utf8();
    }
    out
}

fn markup(text: &str) -> Vec<(Range<usize>, Tok)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(text.len(), |k| i + k + 3);
            push(&mut out, text, i..end, Tok::Comment);
            i = end;
            continue;
        }
        if rest.starts_with('<') {
            let mut j = i + 1;
            if text[j..].starts_with('/') || text[j..].starts_with('!') || text[j..].starts_with('?') {
                j += 1;
            }
            let name_start = j;
            while let Some(c2) = text[j..]
                .chars()
                .next()
                .filter(|c| is_ident(*c) || *c == '-' || *c == ':' || *c == '.')
            {
                j += c2.len_utf8();
            }
            push(&mut out, text, name_start..j, Tok::Tag);
            // Attributes until the closing '>'.
            while j < text.len() && !text[j..].starts_with('>') {
                let c2 = text[j..].chars().next().unwrap();
                if c2 == '"' || c2 == '\'' {
                    let end = string_end(text, j, c2);
                    push(&mut out, text, j..end, Tok::String);
                    j = end;
                } else if is_ident_start(c2) {
                    let a = j;
                    while let Some(c3) = text[j..]
                        .chars()
                        .next()
                        .filter(|c| is_ident(*c) || *c == '-' || *c == ':')
                    {
                        j += c3.len_utf8();
                    }
                    push(&mut out, text, a..j, Tok::Attr);
                } else {
                    j += c2.len_utf8();
                }
            }
            i = j;
            continue;
        }
        i += rest.chars().next().unwrap().len_utf8();
    }
    out
}

fn css(text: &str) -> Vec<(Range<usize>, Tok)> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut depth = 0i32;
    while i < text.len() {
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();
        if let Some(body) = rest.strip_prefix("/*") {
            let end = body.find("*/").map_or(text.len(), |k| i + 2 + k + 2);
            push(&mut out, text, i..end, Tok::Comment);
            i = end;
            continue;
        }
        if rest.starts_with("//") {
            let end = rest.find('\n').map_or(text.len(), |k| i + k);
            push(&mut out, text, i..end, Tok::Comment);
            i = end;
            continue;
        }
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            '"' | '\'' => {
                let end = string_end(text, i, ch);
                push(&mut out, text, i..end, Tok::String);
                i = end;
                continue;
            }
            _ => {}
        }
        if ch.is_ascii_digit() || (ch == '#' && depth > 0) {
            let mut j = i + 1;
            while j < text.len()
                && (text.as_bytes()[j].is_ascii_alphanumeric()
                    || text.as_bytes()[j] == b'.'
                    || text.as_bytes()[j] == b'%')
            {
                j += 1;
            }
            push(&mut out, text, i..j, Tok::Number);
            i = j;
            continue;
        }
        if is_ident_start(ch) || ch == '-' || ch == '.' || ch == '#' || ch == '@' || ch == '$' {
            let mut j = i + ch.len_utf8();
            while let Some(c2) = text[j..].chars().next().filter(|c| is_ident(*c) || *c == '-') {
                j += c2.len_utf8();
            }
            let after = text[j..].trim_start_matches([' ', '\t']).chars().next();
            let tok = if ch == '@' {
                Tok::Keyword
            } else if ch == '$' {
                Tok::Variable
            } else if depth > 0 && after == Some(':') {
                Tok::Attr
            } else if depth > 0 && after == Some('(') {
                Tok::BuiltIn
            } else if depth == 0 {
                match ch {
                    '.' => Tok::Type,
                    '#' => Tok::Title,
                    _ => Tok::Tag,
                }
            } else {
                i = j;
                continue;
            };
            push(&mut out, text, i..j, tok);
            i = j;
            continue;
        }
        i += ch.len_utf8();
    }
    out
}

fn diff(text: &str) -> Vec<(Range<usize>, Tok)> {
    use marklore_core::diffview::{LineKind, lines};
    let mut out = Vec::new();
    for line in lines(text) {
        let token = match line.kind {
            LineKind::File | LineKind::Meta => Tok::DiffMeta,
            LineKind::Hunk => Tok::DiffHunk,
            LineKind::Add => Tok::DiffAdd,
            LineKind::Delete => Tok::DiffDel,
            LineKind::Note => Tok::DiffNote,
            LineKind::Context => continue,
        };
        let content = text[line.bytes.clone()].trim_end_matches(['\r', '\n']);
        push(&mut out, text, line.bytes.start..line.bytes.start + content.len(), token);
    }
    out
}

fn markdown(text: &str) -> Vec<(Range<usize>, Tok)> {
    let mut out = Vec::new();
    let mut at = 0;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let t = line.trim_start_matches(' ');
        if line.len() - t.len() <= 3 {
            let r = at..at + line.len();
            if t.starts_with('#') {
                push(&mut out, text, r, Tok::Heading);
            } else if t.starts_with('>') {
                push(&mut out, text, r, Tok::Comment);
            } else if t.starts_with("```") || t.starts_with("~~~") {
                push(&mut out, text, r, Tok::Keyword);
            } else if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") {
                let lead = line.len() - t.len();
                push(&mut out, text, at + lead..at + lead + 1, Tok::Keyword);
            }
        }
        at += raw.len() + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_valid(code: &str, spans: &[CodeSpan]) {
        let mut prev_end = 0usize;
        for sp in spans {
            assert!(sp.range.start < sp.range.end, "empty span {sp:?}");
            assert!(sp.range.end <= code.len(), "oob span {sp:?}");
            assert!(code.is_char_boundary(sp.range.start), "start boundary");
            assert!(code.is_char_boundary(sp.range.end), "end boundary");
            assert!(sp.range.start >= prev_end, "overlapping spans: {prev_end} vs {sp:?}");
            prev_end = sp.range.end;
        }
    }

    #[test]
    fn rust_js_python_json_bash_markdown_spans() {
        let hl = code_highlight();

        let rust = "#[derive(Debug)]\nfn main<'a>() {\n    let c = '\\n';\n    let s = \"中文\";\n    println!(\"{}\", 42);\n}";
        let rs = spans("Rust", rust);
        assert_valid(rust, &rs);
        assert!(rs.iter().any(|s| &rust[s.range.clone()] == "#[derive(Debug)]" && s.color == hl.comment));
        assert!(rs.iter().any(|s| &rust[s.range.clone()] == "fn" && s.color == hl.keyword));
        assert!(rs.iter().any(|s| &rust[s.range.clone()] == "main" && s.color == hl.function));
        assert!(rs.iter().any(|s| &rust[s.range.clone()] == "'\\n'" && s.color == hl.string));
        assert!(rs.iter().any(|s| &rust[s.range.clone()] == "\"中文\"" && s.color == hl.string));
        assert!(rs.iter().any(|s| &rust[s.range.clone()] == "println!" && s.color == hl.function));
        assert!(rs.iter().any(|s| &rust[s.range.clone()] == "42" && s.color == hl.number));
        assert!(!rs.iter().any(|s| s.italic));

        let ts = "interface Item { id: number; }\nconst f = (x) => `hi` + 10; /* c */";
        let ts_spans = spans("TypeScript", ts);
        assert_valid(ts, &ts_spans);
        assert!(ts_spans.iter().any(|s| &ts[s.range.clone()] == "interface" && s.color == hl.keyword));
        assert!(ts_spans.iter().any(|s| &ts[s.range.clone()] == "Item" && s.color == hl.function));
        assert!(ts_spans.iter().any(|s| &ts[s.range.clone()] == "number" && s.color == hl.function));
        assert!(ts_spans.iter().any(|s| &ts[s.range.clone()] == "`hi`" && s.color == hl.string));
        assert!(ts_spans.iter().any(|s| &ts[s.range.clone()] == "/* c */" && s.color == hl.comment));

        let py = "@dec.wrap\ndef foo(x):\n    s = f\"\"\"a\nb\"\"\"\n    return \"hi\" # end\n";
        let py_spans = spans("Python", py);
        assert_valid(py, &py_spans);
        assert!(py_spans.iter().any(|s| &py[s.range.clone()] == "@dec.wrap" && s.color == hl.comment));
        assert!(py_spans.iter().any(|s| &py[s.range.clone()] == "def" && s.color == hl.keyword));
        assert!(py_spans.iter().any(|s| &py[s.range.clone()] == "foo" && s.color == hl.function));
        assert!(py_spans.iter().any(|s| &py[s.range.clone()] == "f\"\"\"a\nb\"\"\"" && s.color == hl.string));
        assert!(py_spans.iter().any(|s| &py[s.range.clone()] == "# end" && s.color == hl.comment));

        let json = "{\"key\": \"val\", \"n\": -3.5, \"ok\": true}";
        let json_spans = spans("JSON", json);
        assert_valid(json, &json_spans);
        assert!(json_spans.iter().any(|s| &json[s.range.clone()] == "\"key\"" && s.color == hl.attr));
        assert!(json_spans.iter().any(|s| &json[s.range.clone()] == "\"val\"" && s.color == hl.string));
        assert!(json_spans.iter().any(|s| &json[s.range.clone()] == "-3.5" && s.color == hl.number));
        assert!(json_spans.iter().any(|s| &json[s.range.clone()] == "true" && s.color == hl.keyword));

        let sh = "# comment\nif [ -n ${#HOME} ]; then echo $USER; fi";
        let sh_spans = spans("Bash", sh);
        assert_valid(sh, &sh_spans);
        assert!(sh_spans.iter().any(|s| &sh[s.range.clone()] == "# comment" && s.color == hl.comment));
        assert!(sh_spans.iter().any(|s| &sh[s.range.clone()] == "${#HOME}" && s.color == hl.attr));
        assert!(sh_spans.iter().any(|s| &sh[s.range.clone()] == "$USER" && s.color == hl.attr));
        assert!(sh_spans.iter().any(|s| &sh[s.range.clone()] == "if" && s.color == hl.keyword));

        let md = "# Title\n> quote\n- item\n```rs\n";
        let md_spans = spans("Markdown", md);
        assert_valid(md, &md_spans);
        assert!(md_spans.iter().any(|s| &md[s.range.clone()] == "# Title" && s.bold && s.color == hl.function));
        assert!(md_spans.iter().any(|s| &md[s.range.clone()] == "> quote" && s.color == hl.comment));
        assert!(md_spans.iter().any(|s| &md[s.range.clone()] == "-" && s.color == hl.keyword));
        assert!(md_spans.iter().any(|s| &md[s.range.clone()] == "```rs" && s.color == hl.keyword));
    }

    #[test]
    fn extra_languages_and_aliases() {
        let hl = code_highlight();

        let html = "<!-- tip --><a href=\"x\">t</a>";
        let h = spans("HTML", html);
        assert_valid(html, &h);
        assert!(h.iter().any(|s| &html[s.range.clone()] == "<!-- tip -->" && s.color == hl.comment));
        assert!(h.iter().any(|s| &html[s.range.clone()] == "a" && s.color == hl.keyword));
        assert!(h.iter().any(|s| &html[s.range.clone()] == "href" && s.color == hl.attr));
        assert!(h.iter().any(|s| &html[s.range.clone()] == "\"x\"" && s.color == hl.string));

        let css_src = ".card { color: #1e1e1e; margin: 12px; }";
        let c = spans("CSS", css_src);
        assert_valid(css_src, &c);
        assert!(c.iter().any(|s| &css_src[s.range.clone()] == ".card" && s.color == hl.function));
        assert!(c.iter().any(|s| &css_src[s.range.clone()] == "color" && s.color == hl.attr));
        assert!(c.iter().any(|s| &css_src[s.range.clone()] == "#1e1e1e" && s.color == hl.number));

        let sql = "-- q\nSELECT count(id) FROM notes WHERE n = 1;";
        let q = spans("SQL", sql);
        assert_valid(sql, &q);
        assert!(q.iter().any(|s| &sql[s.range.clone()] == "SELECT" && s.color == hl.keyword));
        assert!(q.iter().any(|s| &sql[s.range.clone()] == "count" && s.color == hl.function));

        let df = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n\\ No newline at end of file\n";
        let d = spans("Diff", df);
        assert_valid(df, &d);
        assert!(d.iter().any(|s| &df[s.range.clone()] == "--- a/x" && s.color == hl.diff_meta));
        assert!(d.iter().any(|s| &df[s.range.clone()] == "@@ -1 +1 @@" && s.color == hl.diff_hunk));
        assert!(d.iter().any(|s| &df[s.range.clone()] == "-old" && s.color == hl.diff_del));
        assert!(d.iter().any(|s| &df[s.range.clone()] == "+new" && s.color == hl.diff_add));
        assert!(d.iter().any(|s| &df[s.range.clone()] == "\\ No newline at end of file" && s.color == hl.diff_meta && s.italic));

        assert_eq!(canonical_lang(Some("rs")), Some("Rust"));
        assert_eq!(canonical_lang(Some("tsx")), Some("TypeScript"));
        assert_eq!(canonical_lang(Some("ps1")), Some("PowerShell"));
        assert_eq!(canonical_lang(Some("patch")), Some("Diff"));
        assert_eq!(canonical_lang(Some("plaintext")), None);
        assert_eq!(canonical_lang(Some("text")), None);
        assert_eq!(canonical_lang(Some("unknown_lang")), None);
        assert_eq!(canonical_lang(None), None);
    }
}
