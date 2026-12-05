//! Unified 128-Line Lazy Chunked Syntax Highlighter, Word-Level Unified/Split Diff Card
//! Renderer, and Native ```` ```ui ```` Outline Card Engine (`OC-F31`).
//!
//! Single shared rendering engine consumed by both the conversation transcript
//! (`views/stage/entities_render.rs`) and the right-hand Review / Changes panel
//! (`views/openbot/diff_panel.rs`).

use std::collections::BTreeMap;
use std::ops::Range;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::theme::TdesktopThemePalette;

/// Chunk size (in source lines) for lazy syntax and diff tokenization.
pub const SYNTAX_CHUNK_LINES: usize = 128;

/// Default collapse threshold (lines) for large fenced code blocks in chat bubbles.
pub const CODE_COLLAPSE_THRESHOLD_LINES: usize = 28;

/// Number of preview lines displayed while a large code block is collapsed.
pub const CODE_COLLAPSE_PREVIEW_LINES: usize = 18;

/// Maximum permitted lines in a native ```` ```ui ```` outline fence before graceful fallback.
pub const UI_OUTLINE_MAX_LINES: usize = 120;

/// Maximum permitted nesting depth in a native ```` ```ui ```` outline fence before fallback.
pub const UI_OUTLINE_MAX_DEPTH: usize = 4;

/// Supported syntax highlighting languages for fenced code blocks and diff viewers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxLanguage {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    Json,
    Sql,
    Bash,
    Toml,
    Yaml,
    Html,
    Css,
    Diff,
    Ui,
    PlainText,
}

impl SyntaxLanguage {
    /// Resolves a Markdown fence info string or file extension into a [`SyntaxLanguage`].
    pub fn from_fence(tag: &str) -> Self {
        let lower = tag
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        match lower.as_str() {
            "rust" | "rs" => Self::Rust,
            "typescript" | "ts" | "tsx" | "mts" => Self::TypeScript,
            "javascript" | "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "python" | "py" | "pyi" => Self::Python,
            "go" | "golang" => Self::Go,
            "json" | "jsonc" => Self::Json,
            "sql" | "sqlite" | "postgres" | "mysql" => Self::Sql,
            "bash" | "sh" | "shell" | "zsh" | "fish" => Self::Bash,
            "toml" => Self::Toml,
            "yaml" | "yml" => Self::Yaml,
            "html" | "htm" | "xml" | "svg" => Self::Html,
            "css" | "scss" | "less" => Self::Css,
            "diff" | "patch" => Self::Diff,
            "ui" => Self::Ui,
            _ => Self::PlainText,
        }
    }

    /// Infers a [`SyntaxLanguage`] from a workspace file path.
    pub fn from_path(path: &str) -> Self {
        let ext = path.rsplit('.').next().unwrap_or("");
        Self::from_fence(ext)
    }

    /// Concise display label shown in code card headers.
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::TypeScript => "TypeScript",
            Self::JavaScript => "JavaScript",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::Json => "JSON",
            Self::Sql => "SQL",
            Self::Bash => "Shell",
            Self::Toml => "TOML",
            Self::Yaml => "YAML",
            Self::Html => "HTML",
            Self::Css => "CSS",
            Self::Diff => "Diff",
            Self::Ui => "UI Outline",
            Self::PlainText => "Code",
        }
    }
}

/// Lexical token category used for syntax coloring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Keyword,
    String,
    Comment,
    Number,
    Type,
    Punctuation,
    Identifier,
    Plain,
}

/// Single highlighted byte span inside one source line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxSpan {
    pub start: usize,
    pub end: usize,
    pub kind: TokenKind,
}

/// One tokenized source line with its 1-based line number and ordered non-overlapping spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizedLine {
    pub line_number: usize,
    pub text: String,
    pub spans: Vec<SyntaxSpan>,
}

/// Lazy 128-line chunked syntax document.
///
/// Splits source text into raw lines upfront and tokenizes only the 128-line chunks
/// intersecting the requested `visible_range`, keeping 50,000+ line code/diff views instant.
#[derive(Debug, Clone)]
pub struct ChunkedSyntaxDoc {
    pub language: SyntaxLanguage,
    lines: Vec<String>,
    cache: BTreeMap<usize, Vec<TokenizedLine>>,
    pub max_preview_lines: usize,
    pub is_collapsed: bool,
}

impl ChunkedSyntaxDoc {
    /// Creates a lazy chunked document without eagerly tokenizing all lines.
    pub fn new(language_tag: &str, source: &str) -> Self {
        let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<String> = if normalized.is_empty() {
            Vec::new()
        } else {
            normalized.split('\n').map(str::to_string).collect()
        };
        let is_collapsed = lines.len() > CODE_COLLAPSE_THRESHOLD_LINES;
        Self {
            language: SyntaxLanguage::from_fence(language_tag),
            lines,
            cache: BTreeMap::new(),
            max_preview_lines: CODE_COLLAPSE_PREVIEW_LINES,
            is_collapsed,
        }
    }

    /// Total source line count.
    pub fn total_lines(&self) -> usize {
        self.lines.len()
    }

    /// Total number of 128-line chunks required to cover this document.
    pub fn chunk_count(&self) -> usize {
        self.lines.len().div_ceil(SYNTAX_CHUNK_LINES)
    }

    /// Number of 128-line chunks currently materialized in the lazy cache.
    pub fn cached_chunk_count(&self) -> usize {
        self.cache.len()
    }

    /// Returns `true` when this document exceeds the collapse threshold.
    pub fn is_collapsible(&self) -> bool {
        self.lines.len() > CODE_COLLAPSE_THRESHOLD_LINES
    }

    /// Toggles collapsed / expanded state.
    pub fn toggle_expand(&mut self) {
        self.is_collapsed = !self.is_collapsed;
    }

    /// Sets explicit collapsed state.
    pub fn set_collapsed(&mut self, collapsed: bool) {
        self.is_collapsed = collapsed;
    }

    /// Lazily tokenizes and caches the 128-line chunk at `chunk_idx`.
    pub fn tokenize_chunk(&mut self, chunk_idx: usize) -> &[TokenizedLine] {
        if !self.cache.contains_key(&chunk_idx) {
            let start_line = chunk_idx.saturating_mul(SYNTAX_CHUNK_LINES);
            let end_line = start_line
                .saturating_add(SYNTAX_CHUNK_LINES)
                .min(self.lines.len());
            let mut tokenized = Vec::with_capacity(end_line.saturating_sub(start_line));
            if start_line < end_line {
                for (offset, raw) in self.lines[start_line..end_line].iter().enumerate() {
                    let line_number = start_line + offset + 1;
                    tokenized.push(tokenize_line(self.language, line_number, raw));
                }
            }
            self.cache.insert(chunk_idx, tokenized);
        }
        self.cache
            .get(&chunk_idx)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Materializes only the 128-line chunks intersecting `start_line..end_line` (0-based).
    pub fn visible_lines(&mut self, start_line: usize, end_line: usize) -> Vec<TokenizedLine> {
        let clamped_start = start_line.min(self.lines.len());
        let clamped_end = end_line.min(self.lines.len());
        if clamped_start >= clamped_end {
            return Vec::new();
        }
        let first_chunk = clamped_start / SYNTAX_CHUNK_LINES;
        let last_chunk = clamped_end.saturating_sub(1) / SYNTAX_CHUNK_LINES;
        let mut out = Vec::with_capacity(clamped_end - clamped_start);
        for chunk_idx in first_chunk..=last_chunk {
            let chunk_start = chunk_idx.saturating_mul(SYNTAX_CHUNK_LINES);
            let chunk_lines = self.tokenize_chunk(chunk_idx);
            for (rel_idx, item) in chunk_lines.iter().enumerate() {
                let global_idx = chunk_start + rel_idx;
                if global_idx >= clamped_start && global_idx < clamped_end {
                    out.push(item.clone());
                }
            }
        }
        out
    }
}

/// Tokenizes a single source line into sorted, non-overlapping [`SyntaxSpan`]s.
pub fn tokenize_line(language: SyntaxLanguage, line_number: usize, line: &str) -> TokenizedLine {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut spans = Vec::new();
    let mut i = 0usize;

    let hash_comments = matches!(
        language,
        SyntaxLanguage::Python | SyntaxLanguage::Bash | SyntaxLanguage::Toml | SyntaxLanguage::Yaml
    );
    let slash_comments = matches!(
        language,
        SyntaxLanguage::Rust
            | SyntaxLanguage::TypeScript
            | SyntaxLanguage::JavaScript
            | SyntaxLanguage::Go
            | SyntaxLanguage::Css
            | SyntaxLanguage::Json
    );
    let dash_comments = matches!(language, SyntaxLanguage::Sql);

    while i < len {
        let b = bytes[i];

        // Skip ASCII whitespace cleanly.
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Line comments: `//`, `#`, `--`, or `<!--`
        if slash_comments && i + 1 < len && b == b'/' && bytes[i + 1] == b'/' {
            spans.push(SyntaxSpan {
                start: i,
                end: len,
                kind: TokenKind::Comment,
            });
            break;
        }
        if slash_comments && i + 1 < len && b == b'/' && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < len { i + 2 } else { len };
            spans.push(SyntaxSpan {
                start,
                end: i,
                kind: TokenKind::Comment,
            });
            continue;
        }
        if hash_comments && b == b'#' {
            spans.push(SyntaxSpan {
                start: i,
                end: len,
                kind: TokenKind::Comment,
            });
            break;
        }
        if dash_comments && i + 1 < len && b == b'-' && bytes[i + 1] == b'-' {
            spans.push(SyntaxSpan {
                start: i,
                end: len,
                kind: TokenKind::Comment,
            });
            break;
        }
        if matches!(language, SyntaxLanguage::Html)
            && i + 3 < len
            && &bytes[i..i + 4] == b"<!--"
        {
            spans.push(SyntaxSpan {
                start: i,
                end: len,
                kind: TokenKind::Comment,
            });
            break;
        }

        // String literals (`"`, `'`, `` ` ``) — excluding Rust lifetimes like `'a`.
        let is_string_delim = b == b'"'
            || b == b'`'
            || (b == b'\''
                && (!matches!(language, SyntaxLanguage::Rust)
                    || is_rust_char_literal(bytes, i)));
        if is_string_delim {
            let delim = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == delim {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let end = snap_valid_boundary(line, i);
            spans.push(SyntaxSpan {
                start,
                end,
                kind: TokenKind::String,
            });
            i = end;
            continue;
        }

        // Numeric literals (`42`, `0xff`, `3.14`, `1_000`).
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            spans.push(SyntaxSpan {
                start,
                end: i,
                kind: TokenKind::Number,
            });
            continue;
        }

        // Identifiers, keywords, and types.
        if b.is_ascii_alphabetic() || b == b'_' || (matches!(language, SyntaxLanguage::Css) && b == b'@')
        {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || (matches!(language, SyntaxLanguage::Css | SyntaxLanguage::Html)
                        && bytes[i] == b'-'))
            {
                i += 1;
            }
            let word = &line[start..i];
            let kind = classify_word(language, word);
            spans.push(SyntaxSpan {
                start,
                end: i,
                kind,
            });
            continue;
        }

        // Non-ASCII UTF-8 character (identifiers/prose in comments or unicode text).
        if !b.is_ascii() {
            let ch_len = line[i..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
            i = (i + ch_len).min(len);
            continue;
        }

        // Punctuation / operators.
        let start = i;
        i += 1;
        spans.push(SyntaxSpan {
            start,
            end: i,
            kind: TokenKind::Punctuation,
        });
    }

    TokenizedLine {
        line_number,
        text: line.to_string(),
        spans,
    }
}

fn is_rust_char_literal(bytes: &[u8], idx: usize) -> bool {
    if idx + 2 < bytes.len() && bytes[idx + 1] != b'\\' && bytes[idx + 2] == b'\'' {
        return true;
    }
    if idx + 3 < bytes.len() && bytes[idx + 1] == b'\\' && bytes[idx + 3] == b'\'' {
        return true;
    }
    false
}

fn snap_valid_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn classify_word(language: SyntaxLanguage, word: &str) -> TokenKind {
    if is_keyword(language, word) {
        return TokenKind::Keyword;
    }
    if is_builtin_type(language, word) {
        return TokenKind::Type;
    }
    let mut chars = word.chars();
    if let Some(first) = chars.next() {
        if first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase()) {
            return TokenKind::Type;
        }
    }
    TokenKind::Identifier
}

fn is_keyword(language: SyntaxLanguage, word: &str) -> bool {
    match language {
        SyntaxLanguage::Rust => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "use"
                | "where"
                | "while"
        ),
        SyntaxLanguage::TypeScript | SyntaxLanguage::JavaScript => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "interface"
                | "let"
                | "new"
                | "null"
                | "of"
                | "private"
                | "public"
                | "readonly"
                | "return"
                | "static"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "var"
                | "void"
                | "while"
        ),
        SyntaxLanguage::Python => matches!(
            word,
            "and" | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "False"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "match"
                | "None"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "True"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        SyntaxLanguage::Go => matches!(
            word,
            "break" | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "false"
                | "for"
                | "func"
                | "go"
                | "if"
                | "import"
                | "interface"
                | "map"
                | "nil"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "true"
                | "type"
                | "var"
        ),
        SyntaxLanguage::Json | SyntaxLanguage::Toml | SyntaxLanguage::Yaml => {
            matches!(word, "true" | "false" | "null" | "yes" | "no" | "on" | "off")
        }
        SyntaxLanguage::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "SELECT"
                    | "FROM"
                    | "WHERE"
                    | "INSERT"
                    | "INTO"
                    | "VALUES"
                    | "UPDATE"
                    | "SET"
                    | "DELETE"
                    | "CREATE"
                    | "TABLE"
                    | "INDEX"
                    | "JOIN"
                    | "LEFT"
                    | "INNER"
                    | "ON"
                    | "GROUP"
                    | "ORDER"
                    | "BY"
                    | "LIMIT"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "NULL"
                    | "PRIMARY"
                    | "KEY"
                    | "UNIQUE"
                    | "IF"
                    | "EXISTS"
                    | "BEGIN"
                    | "COMMIT"
            )
        }
        SyntaxLanguage::Bash => matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "in"
                | "do"
                | "done"
                | "while"
                | "case"
                | "esac"
                | "function"
                | "export"
                | "local"
                | "return"
                | "exit"
                | "set"
                | "echo"
                | "cd"
                | "true"
                | "false"
        ),
        SyntaxLanguage::Html => matches!(
            word,
            "div" | "span" | "section" | "main" | "header" | "footer" | "button" | "input"
                | "form" | "script" | "style" | "head" | "body" | "html" | "a" | "p" | "ul" | "li"
        ),
        SyntaxLanguage::Css => word.starts_with('@')
            || matches!(
                word,
                "display" | "flex" | "grid" | "color" | "background" | "border" | "padding"
                    | "margin" | "position" | "width" | "height" | "font-size" | "important"
            ),
        SyntaxLanguage::Diff | SyntaxLanguage::Ui | SyntaxLanguage::PlainText => false,
    }
}

fn is_builtin_type(language: SyntaxLanguage, word: &str) -> bool {
    match language {
        SyntaxLanguage::Rust => matches!(
            word,
            "bool" | "char"
                | "str"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "f32"
                | "f64"
                | "String"
                | "Vec"
                | "Option"
                | "Result"
                | "HashMap"
                | "BTreeMap"
                | "HashSet"
                | "Box"
                | "Arc"
                | "Rc"
        ),
        SyntaxLanguage::TypeScript | SyntaxLanguage::JavaScript => matches!(
            word,
            "string" | "number" | "boolean" | "unknown" | "never" | "any" | "Promise" | "Record"
                | "Array" | "Map" | "Set"
        ),
        SyntaxLanguage::Python => {
            matches!(word, "int" | "float" | "str" | "bool" | "list" | "dict" | "tuple" | "set" | "bytes")
        }
        SyntaxLanguage::Go => matches!(
            word,
            "bool" | "byte" | "error" | "float32" | "float64" | "int" | "int32" | "int64" | "rune"
                | "string" | "uint" | "uint32" | "uint64"
        ),
        SyntaxLanguage::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(up.as_str(), "INTEGER" | "TEXT" | "REAL" | "BLOB" | "BIGINT" | "BOOLEAN" | "VARCHAR")
        }
        _ => false,
    }
}

/// Maps a [`TokenKind`] to a high-contrast theme color for dark or light mode.
pub fn token_color(kind: TokenKind, is_dark: bool) -> Rgba {
    let hex = if is_dark {
        match kind {
            TokenKind::Keyword => 0xC678DD,
            TokenKind::String => 0x98C379,
            TokenKind::Comment => 0x7F848E,
            TokenKind::Number => 0xD19A66,
            TokenKind::Type => 0xE5C07B,
            TokenKind::Punctuation => 0xABB2BF,
            TokenKind::Identifier => 0x61AFEF,
            TokenKind::Plain => 0xDCDCDC,
        }
    } else {
        match kind {
            TokenKind::Keyword => 0x9333EA,
            TokenKind::String => 0x15803D,
            TokenKind::Comment => 0x6B7280,
            TokenKind::Number => 0xB45309,
            TokenKind::Type => 0x0369A1,
            TokenKind::Punctuation => 0x4B5563,
            TokenKind::Identifier => 0x1D4ED8,
            TokenKind::Plain => 0x1F2937,
        }
    };
    rgb(hex)
}

// ---------------------------------------------------------------------------
// Binary / Non-UTF-8 Safety
// ---------------------------------------------------------------------------

/// Detects binary or non-UTF-8 payloads without panicking.
pub fn is_binary_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let sample_len = bytes.len().min(8192);
    let sample = &bytes[..sample_len];
    if sample.contains(&0u8) {
        return true;
    }
    if std::str::from_utf8(bytes).is_err() {
        return true;
    }
    let control_count = sample
        .iter()
        .filter(|&&b| b < 0x09 || (b > 0x0D && b < 0x20))
        .count();
    control_count.saturating_mul(10) > sample_len
}

/// Detects binary markers in a diff text payload (NUL bytes or git binary headers).
pub fn is_binary_text(text: &str) -> bool {
    text.as_bytes().contains(&0u8)
        || text.contains("Binary files ")
        || text.contains("GIT binary patch")
        || text.contains("Binary file ")
}

/// Renders a safe, panic-free placeholder card for binary or non-UTF-8 files.
pub fn render_binary_placeholder(file_path: Option<&str>, palette: &TdesktopThemePalette) -> Div {
    let is_dark = palette.mode.is_dark();
    let bg = if is_dark { rgb(0x1C1C1E) } else { rgb(0xF3F4F6) };
    let border = TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.55);
    let title = match file_path {
        Some(path) if !path.trim().is_empty() => format!("Binary file: {path}"),
        _ => "Binary or non-UTF-8 file".to_string(),
    };
    div()
        .w_full()
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(palette.text_primary))
                .child(title),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(rgb(palette.text_secondary))
                .child("Binary or non-UTF-8 content cannot preview diff inline."),
        )
}

// ---------------------------------------------------------------------------
// Unified & Split Word-Level Diff Engine
// ---------------------------------------------------------------------------

/// Presentation mode for diff cards (both chat transcript and Review / Changes panel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffViewMode {
    #[default]
    Unified,
    Split,
}

impl DiffViewMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unified => "Unified",
            Self::Split => "Split",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Unified => Self::Split,
            Self::Split => Self::Unified,
        }
    }
}

/// Semantic line role in a unified or split diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffLineKind {
    Added,
    Removed,
    Context,
    Hunk,
    Meta,
}

/// Intraline word-level diff span on a single [`DiffLine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WordSpan {
    pub start: usize,
    pub end: usize,
    pub changed: bool,
}

/// Single parsed diff line with old/new line numbers and intraline word highlights.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line_no: Option<usize>,
    pub new_line_no: Option<usize>,
    pub content: String,
    pub word_spans: Vec<WordSpan>,
}

/// One side-by-side split diff row pairing an optional removed/left line and added/right line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitDiffRow {
    pub left: Option<DiffLine>,
    pub right: Option<DiffLine>,
}

/// Parsed unified diff document supporting lazy 128-line chunk slicing and word-level highlights.
#[derive(Debug, Clone)]
pub struct ParsedDiffDoc {
    pub file_header: Option<String>,
    pub is_binary: bool,
    pub lines: Vec<DiffLine>,
    pub added_count: usize,
    pub removed_count: usize,
    chunk_cache: BTreeMap<usize, Vec<DiffLine>>,
}

impl ParsedDiffDoc {
    /// Total diff lines (including hunks and context).
    pub fn total_lines(&self) -> usize {
        self.lines.len()
    }

    /// Returns lines in the requested 128-line chunk, lazily computing intraline word spans.
    pub fn diff_chunk(&mut self, chunk_idx: usize) -> &[DiffLine] {
        if !self.chunk_cache.contains_key(&chunk_idx) {
            let start_line = chunk_idx.saturating_mul(SYNTAX_CHUNK_LINES);
            let end_line = start_line
                .saturating_add(SYNTAX_CHUNK_LINES)
                .min(self.lines.len());
            let mut slice = if start_line < end_line {
                self.lines[start_line..end_line].to_vec()
            } else {
                Vec::new()
            };
            annotate_intraline_word_diffs(&mut slice);
            self.chunk_cache.insert(chunk_idx, slice);
        }
        self.chunk_cache
            .get(&chunk_idx)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Slices only the 128-line chunks intersecting `start_line..end_line`.
    pub fn visible_diff_lines(&mut self, start_line: usize, end_line: usize) -> Vec<DiffLine> {
        let clamped_start = start_line.min(self.lines.len());
        let clamped_end = end_line.min(self.lines.len());
        if clamped_start >= clamped_end {
            return Vec::new();
        }
        let first_chunk = clamped_start / SYNTAX_CHUNK_LINES;
        let last_chunk = clamped_end.saturating_sub(1) / SYNTAX_CHUNK_LINES;
        let mut out = Vec::with_capacity(clamped_end - clamped_start);
        for chunk_idx in first_chunk..=last_chunk {
            let chunk_start = chunk_idx.saturating_mul(SYNTAX_CHUNK_LINES);
            let chunk = self.diff_chunk(chunk_idx);
            for (rel_idx, item) in chunk.iter().enumerate() {
                let global_idx = chunk_start + rel_idx;
                if global_idx >= clamped_start && global_idx < clamped_end {
                    out.push(item.clone());
                }
            }
        }
        out
    }
}

/// Computes intraline word-level changed byte spans between an old line and a new line.
///
/// Uses UTF-8 safe word token matching over common prefix and common suffix so edited
/// tokens inside modified lines receive crisp intraline emphasis without panicking.
pub fn compute_word_diff(old_line: &str, new_line: &str) -> (Vec<WordSpan>, Vec<WordSpan>) {
    if old_line == new_line {
        let old_spans = if old_line.is_empty() {
            Vec::new()
        } else {
            vec![WordSpan {
                start: 0,
                end: old_line.len(),
                changed: false,
            }]
        };
        let new_spans = if new_line.is_empty() {
            Vec::new()
        } else {
            vec![WordSpan {
                start: 0,
                end: new_line.len(),
                changed: false,
            }]
        };
        return (old_spans, new_spans);
    }

    let old_tokens = split_word_ranges(old_line);
    let new_tokens = split_word_ranges(new_line);

    let mut prefix = 0usize;
    let min_tokens = old_tokens.len().min(new_tokens.len());
    while prefix < min_tokens {
        let (os, oe) = old_tokens[prefix];
        let (ns, ne) = new_tokens[prefix];
        if &old_line[os..oe] == &new_line[ns..ne] {
            prefix += 1;
        } else {
            break;
        }
    }

    let mut suffix = 0usize;
    while suffix + prefix < min_tokens {
        let (os, oe) = old_tokens[old_tokens.len() - 1 - suffix];
        let (ns, ne) = new_tokens[new_tokens.len() - 1 - suffix];
        if &old_line[os..oe] == &new_line[ns..ne] {
            suffix += 1;
        } else {
            break;
        }
    }

    let old_spans = build_word_spans_from_tokens(old_line.len(), &old_tokens, prefix, suffix);
    let new_spans = build_word_spans_from_tokens(new_line.len(), &new_tokens, prefix, suffix);
    (old_spans, new_spans)
}

fn split_word_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut iter = text.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        let is_word = ch.is_alphanumeric() || ch == '_';
        let is_ws = ch.is_whitespace();
        let mut end = start + ch.len_utf8();
        while let Some(&(next_idx, next_ch)) = iter.peek() {
            let same_class = if is_word {
                next_ch.is_alphanumeric() || next_ch == '_'
            } else if is_ws {
                next_ch.is_whitespace()
            } else {
                false
            };
            if same_class {
                end = next_idx + next_ch.len_utf8();
                iter.next();
            } else {
                break;
            }
        }
        ranges.push((start, end));
    }
    ranges
}

fn build_word_spans_from_tokens(
    total_len: usize,
    tokens: &[(usize, usize)],
    prefix: usize,
    suffix: usize,
) -> Vec<WordSpan> {
    if total_len == 0 || tokens.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let changed_start_idx = prefix;
    let changed_end_idx = tokens.len().saturating_sub(suffix);

    if changed_start_idx > 0 {
        let prefix_end = tokens[changed_start_idx - 1].1;
        if prefix_end > 0 {
            spans.push(WordSpan {
                start: 0,
                end: prefix_end,
                changed: false,
            });
        }
    }
    if changed_start_idx < changed_end_idx {
        let mid_start = tokens[changed_start_idx].0;
        let mid_end = tokens[changed_end_idx - 1].1;
        if mid_start < mid_end {
            spans.push(WordSpan {
                start: mid_start,
                end: mid_end,
                changed: true,
            });
        }
    }
    if suffix > 0 && changed_end_idx < tokens.len() {
        let suf_start = tokens[changed_end_idx].0;
        if suf_start < total_len {
            spans.push(WordSpan {
                start: suf_start,
                end: total_len,
                changed: false,
            });
        }
    }
    spans
}

fn annotate_intraline_word_diffs(lines: &mut [DiffLine]) {
    let mut i = 0usize;
    while i < lines.len() {
        if lines[i].kind != DiffLineKind::Removed {
            i += 1;
            continue;
        }
        let rem_start = i;
        while i < lines.len() && lines[i].kind == DiffLineKind::Removed {
            i += 1;
        }
        let rem_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].kind == DiffLineKind::Added {
            i += 1;
        }
        let add_end = i;
        let pair_count = (rem_end - rem_start).min(add_end - add_start);
        for k in 0..pair_count {
            let (old_spans, new_spans) =
                compute_word_diff(&lines[rem_start + k].content, &lines[add_start + k].content);
            lines[rem_start + k].word_spans = old_spans;
            lines[add_start + k].word_spans = new_spans;
        }
    }
}

/// Parses a unified diff string into a [`ParsedDiffDoc`], preserving binary safety and
/// computing intraline word spans lazily per 128-line chunk (eagerly for small diffs <= 128 lines).
pub fn parse_unified_diff(raw: &str) -> ParsedDiffDoc {
    if is_binary_text(raw) {
        return ParsedDiffDoc {
            file_header: extract_diff_header(raw),
            is_binary: true,
            lines: Vec::new(),
            added_count: 0,
            removed_count: 0,
            chunk_cache: BTreeMap::new(),
        };
    }

    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    let mut file_header: Option<String> = None;
    let mut old_line: usize = 1;
    let mut new_line: usize = 1;
    let mut added_count = 0usize;
    let mut removed_count = 0usize;

    for raw_line in normalized.split('\n') {
        if let Some(rest) = raw_line.strip_prefix("diff --git ") {
            if file_header.is_none() {
                file_header = Some(rest.to_string());
            }
            lines.push(DiffLine {
                kind: DiffLineKind::Meta,
                old_line_no: None,
                new_line_no: None,
                content: raw_line.to_string(),
                word_spans: Vec::new(),
            });
            continue;
        }
        if raw_line.starts_with("--- ") || raw_line.starts_with("+++ ") || raw_line.starts_with("index ") {
            if let Some(path) = raw_line.strip_prefix("+++ b/") {
                file_header = Some(path.to_string());
            } else if let Some(path) = raw_line.strip_prefix("+++ ") {
                if file_header.is_none() && path != "/dev/null" {
                    file_header = Some(path.to_string());
                }
            }
            lines.push(DiffLine {
                kind: DiffLineKind::Meta,
                old_line_no: None,
                new_line_no: None,
                content: raw_line.to_string(),
                word_spans: Vec::new(),
            });
            continue;
        }
        if raw_line.starts_with("@@") {
            let (parsed_old, parsed_new) = parse_hunk_header_starts(raw_line);
            old_line = parsed_old;
            new_line = parsed_new;
            lines.push(DiffLine {
                kind: DiffLineKind::Hunk,
                old_line_no: None,
                new_line_no: None,
                content: raw_line.to_string(),
                word_spans: Vec::new(),
            });
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix('+') {
            added_count += 1;
            lines.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line_no: None,
                new_line_no: Some(new_line),
                content: rest.to_string(),
                word_spans: Vec::new(),
            });
            new_line = new_line.saturating_add(1);
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix('-') {
            removed_count += 1;
            lines.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line_no: Some(old_line),
                new_line_no: None,
                content: rest.to_string(),
                word_spans: Vec::new(),
            });
            old_line = old_line.saturating_add(1);
            continue;
        }
        let body = raw_line.strip_prefix(' ').unwrap_or(raw_line);
        lines.push(DiffLine {
            kind: DiffLineKind::Context,
            old_line_no: Some(old_line),
            new_line_no: Some(new_line),
            content: body.to_string(),
            word_spans: Vec::new(),
        });
        old_line = old_line.saturating_add(1);
        new_line = new_line.saturating_add(1);
    }

    if lines.len() <= SYNTAX_CHUNK_LINES {
        annotate_intraline_word_diffs(&mut lines);
    }

    ParsedDiffDoc {
        file_header,
        is_binary: false,
        lines,
        added_count,
        removed_count,
        chunk_cache: BTreeMap::new(),
    }
}

fn extract_diff_header(raw: &str) -> Option<String> {
    for line in raw.lines().take(6) {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            return Some(rest.to_string());
        }
        if let Some(rest) = line.strip_prefix("Binary files ") {
            return Some(rest.to_string());
        }
    }
    None
}

fn parse_hunk_header_starts(header: &str) -> (usize, usize) {
    let mut old_start = 1usize;
    let mut new_start = 1usize;
    for token in header.split_whitespace() {
        if let Some(rest) = token.strip_prefix('-') {
            if let Some(num) = rest.split(',').next().and_then(|s| s.parse::<usize>().ok()) {
                old_start = num.max(1);
            }
        } else if let Some(rest) = token.strip_prefix('+') {
            if let Some(num) = rest.split(',').next().and_then(|s| s.parse::<usize>().ok()) {
                new_start = num.max(1);
            }
        }
    }
    (old_start, new_start)
}

/// Converts a slice of unified [`DiffLine`]s into side-by-side [`SplitDiffRow`]s.
pub fn build_split_diff_rows(lines: &[DiffLine]) -> Vec<SplitDiffRow> {
    let mut rows = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        match lines[i].kind {
            DiffLineKind::Removed => {
                let rem_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Removed {
                    i += 1;
                }
                let rem_end = i;
                let add_start = i;
                while i < lines.len() && lines[i].kind == DiffLineKind::Added {
                    i += 1;
                }
                let add_end = i;
                let max_len = (rem_end - rem_start).max(add_end - add_start);
                for k in 0..max_len {
                    let left = lines.get(rem_start + k).filter(|_| rem_start + k < rem_end).cloned();
                    let right = lines.get(add_start + k).filter(|_| add_start + k < add_end).cloned();
                    rows.push(SplitDiffRow { left, right });
                }
            }
            DiffLineKind::Added => {
                rows.push(SplitDiffRow {
                    left: None,
                    right: Some(lines[i].clone()),
                });
                i += 1;
            }
            DiffLineKind::Context | DiffLineKind::Hunk | DiffLineKind::Meta => {
                rows.push(SplitDiffRow {
                    left: Some(lines[i].clone()),
                    right: Some(lines[i].clone()),
                });
                i += 1;
            }
        }
    }
    rows
}

/// Returns `true` when a fenced code block should be rendered as a diff card.
pub fn is_diff_fence(language: &str, code: &str) -> bool {
    let lang = language.trim().to_ascii_lowercase();
    if lang == "diff" || lang == "patch" {
        return true;
    }
    if lang.is_empty() {
        let trimmed = code.trim_start();
        return trimmed.starts_with("diff --git ")
            || (trimmed.starts_with("--- ") && trimmed.contains("\n+++ "));
    }
    false
}

/// Renders a unified or side-by-side split diff card over `visible_range` (clamped to 128-line chunks).
pub fn render_diff_card(
    doc: &mut ParsedDiffDoc,
    mode: DiffViewMode,
    visible_range: Range<usize>,
    palette: &TdesktopThemePalette,
) -> Div {
    let is_dark = palette.mode.is_dark();
    if doc.is_binary {
        return render_binary_placeholder(doc.file_header.as_deref(), palette);
    }

    let bg = if is_dark { rgb(0x141416) } else { rgb(0xFAFAFC) };
    let border = TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.50);
    let hunk_bg = if is_dark {
        TdesktopThemePalette::rgba_with_alpha(0x3B82F6, 0.14)
    } else {
        TdesktopThemePalette::rgba_with_alpha(0x2563EB, 0.10)
    };
    let hunk_fg = if is_dark { rgb(0x93C5FD) } else { rgb(0x1D4ED8) };
    let gutter_fg = rgb(palette.text_secondary);

    let slice = doc.visible_diff_lines(visible_range.start, visible_range.end);
    let mut container = div()
        .w_full()
        .min_w(px(0.0))
        .rounded(px(8.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .overflow_hidden()
        .flex()
        .flex_col();

    // Compact diff summary strip
    let header_title = doc
        .file_header
        .clone()
        .unwrap_or_else(|| "Diff".to_string());
    container = container.child(
        div()
            .w_full()
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.text_primary))
                    .truncate()
                    .child(header_title),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x22C55E))
                            .child(format!("+{}", doc.added_count)),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xEF4444))
                            .child(format!("-{}", doc.removed_count)),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(gutter_fg)
                            .child(mode.label()),
                    ),
            ),
    );

    match mode {
        DiffViewMode::Unified => {
            for line in &slice {
                container = container.child(render_unified_diff_line(line, is_dark, hunk_bg, hunk_fg, palette));
            }
        }
        DiffViewMode::Split => {
            let split_rows = build_split_diff_rows(&slice);
            for row in &split_rows {
                let is_hunk = row
                    .left
                    .as_ref()
                    .is_some_and(|l| matches!(l.kind, DiffLineKind::Hunk | DiffLineKind::Meta));
                if is_hunk {
                    if let Some(hunk_line) = &row.left {
                        container = container.child(
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(3.0))
                                .bg(hunk_bg)
                                .text_size(px(11.0))
                                .text_color(hunk_fg)
                                .child(hunk_line.content.clone()),
                        );
                    }
                    continue;
                }
                container = container.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .child(render_split_diff_cell(row.left.as_ref(), true, is_dark, palette))
                        .child(
                            div()
                                .w(px(1.0))
                                .flex_shrink_0()
                                .bg(border),
                        )
                        .child(render_split_diff_cell(row.right.as_ref(), false, is_dark, palette)),
                );
            }
        }
    }

    container
}

/// Convenience helper parsing and rendering a visible line window of a diff string with
/// a bounded 64-entry LRU cache (preserving parsed hunks and lazy chunk word-diff caches across frames).
pub fn render_diff_card_from_str_window(
    raw: &str,
    mode: DiffViewMode,
    start_line: usize,
    window_lines: usize,
    palette: &TdesktopThemePalette,
) -> Div {
    use std::collections::hash_map::DefaultHasher;
    use std::collections::{HashMap, VecDeque};
    use std::hash::{Hash, Hasher};
    use std::sync::OnceLock;

    const MAX_DIFF_PARSE_CACHE: usize = 64;
    type DiffCacheKey = (u64, usize);

    struct CachedDiffEntry {
        raw: String,
        doc: ParsedDiffDoc,
    }

    struct DiffDocLru {
        entries: HashMap<DiffCacheKey, CachedDiffEntry>,
        order: VecDeque<DiffCacheKey>,
    }

    impl DiffDocLru {
        fn new() -> Self {
            Self {
                entries: HashMap::with_capacity(32),
                order: VecDeque::with_capacity(32),
            }
        }

        fn touch(&mut self, key: DiffCacheKey) {
            if let Some(pos) = self.order.iter().rposition(|k| *k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
        }

        fn get_or_parse_mut(&mut self, key: DiffCacheKey, raw: &str) -> &mut ParsedDiffDoc {
            let matches_cached = self
                .entries
                .get(&key)
                .is_some_and(|entry| entry.raw == raw);
            if !matches_cached {
                let doc = parse_unified_diff(raw);
                if !self.entries.contains_key(&key) {
                    while self.entries.len() >= MAX_DIFF_PARSE_CACHE {
                        if let Some(oldest) = self.order.pop_front() {
                            self.entries.remove(&oldest);
                        } else {
                            break;
                        }
                    }
                }
                self.entries.insert(
                    key,
                    CachedDiffEntry {
                        raw: raw.to_owned(),
                        doc,
                    },
                );
            }
            self.touch(key);
            &mut self
                .entries
                .entry(key)
                .or_insert_with(|| CachedDiffEntry {
                    raw: raw.to_owned(),
                    doc: parse_unified_diff(raw),
                })
                .doc
        }
    }

    static DIFF_DOC_CACHE: OnceLock<parking_lot::Mutex<DiffDocLru>> = OnceLock::new();

    let mut hasher = DefaultHasher::new();
    raw.hash(&mut hasher);
    let key = (hasher.finish(), raw.len());

    let cache = DIFF_DOC_CACHE.get_or_init(|| parking_lot::Mutex::new(DiffDocLru::new()));
    let mut guard = cache.lock();
    let doc = guard.get_or_parse_mut(key, raw);
    let total = doc.total_lines();
    let start = start_line.min(total);
    let end = start.saturating_add(window_lines.max(1)).min(total);
    render_diff_card(doc, mode, start..end, palette)
}

/// Convenience helper parsing and rendering a diff string in one call (capped to 128 visible lines).
pub fn render_diff_card_from_str(
    raw: &str,
    mode: DiffViewMode,
    palette: &TdesktopThemePalette,
) -> Div {
    render_diff_card_from_str_window(raw, mode, 0, SYNTAX_CHUNK_LINES, palette)
}

fn diff_line_colors(kind: DiffLineKind, is_dark: bool) -> (Option<Rgba>, Rgba, Rgba) {
    match kind {
        DiffLineKind::Added => {
            let line_bg = TdesktopThemePalette::rgba_with_alpha(0x22C55E, if is_dark { 0.16 } else { 0.14 });
            let word_bg = TdesktopThemePalette::rgba_with_alpha(0x22C55E, if is_dark { 0.36 } else { 0.32 });
            let marker = if is_dark { rgb(0x4ADE80) } else { rgb(0x15803D) };
            (Some(line_bg), word_bg, marker)
        }
        DiffLineKind::Removed => {
            let line_bg = TdesktopThemePalette::rgba_with_alpha(0xEF4444, if is_dark { 0.16 } else { 0.14 });
            let word_bg = TdesktopThemePalette::rgba_with_alpha(0xEF4444, if is_dark { 0.36 } else { 0.32 });
            let marker = if is_dark { rgb(0xF87171) } else { rgb(0xB91C1C) };
            (Some(line_bg), word_bg, marker)
        }
        _ => (
            None,
            TdesktopThemePalette::rgba_with_alpha(0x000000, 0.0),
            rgb(if is_dark { 0x9CA3AF } else { 0x6B7280 }),
        ),
    }
}

fn build_diff_styled_text(line: &DiffLine, word_bg: Rgba) -> StyledText {
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for span in &line.word_spans {
        if span.changed && span.start < span.end && span.end <= line.content.len() {
            let mut hs = HighlightStyle::default();
            hs.background_color = Some(Hsla::from(word_bg));
            hs.font_weight = Some(FontWeight::SEMIBOLD);
            highlights.push((span.start..span.end, hs));
        }
    }
    let text = SharedString::from(if line.content.is_empty() {
        " ".to_string()
    } else {
        line.content.clone()
    });
    if highlights.is_empty() {
        StyledText::new(text)
    } else {
        StyledText::new(text).with_highlights(highlights)
    }
}

fn render_unified_diff_line(
    line: &DiffLine,
    is_dark: bool,
    hunk_bg: Rgba,
    hunk_fg: Rgba,
    palette: &TdesktopThemePalette,
) -> Div {
    if matches!(line.kind, DiffLineKind::Hunk | DiffLineKind::Meta) {
        return div()
            .w_full()
            .px(px(10.0))
            .py(px(3.0))
            .bg(hunk_bg)
            .text_size(px(11.0))
            .text_color(hunk_fg)
            .child(line.content.clone());
    }

    let (row_bg, word_bg, marker_fg) = diff_line_colors(line.kind, is_dark);
    let prefix = match line.kind {
        DiffLineKind::Added => "+",
        DiffLineKind::Removed => "-",
        _ => " ",
    };
    let old_no = line
        .old_line_no
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".to_string());
    let new_no = line
        .new_line_no
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".to_string());
    let gutter_fg = TdesktopThemePalette::rgba_with_alpha(palette.text_secondary, 0.72);

    div()
        .w_full()
        .px(px(8.0))
        .py(px(1.5))
        .when_some(row_bg, |el, c| el.bg(c))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(6.0))
        .text_size(px(12.0))
        .line_height(px(17.5))
        .child(
            div()
                .flex_shrink_0()
                .text_color(gutter_fg)
                .child(format!("{old_no} {new_no}")),
        )
        .child(
            div()
                .w(px(10.0))
                .flex_shrink_0()
                .font_weight(FontWeight::BOLD)
                .text_color(marker_fg)
                .child(prefix),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_color(rgb(palette.text_primary))
                .child(build_diff_styled_text(line, word_bg)),
        )
}

fn render_split_diff_cell(
    line: Option<&DiffLine>,
    is_left: bool,
    is_dark: bool,
    palette: &TdesktopThemePalette,
) -> Div {
    let Some(line) = line else {
        return div()
            .flex_1()
            .min_w(px(0.0))
            .px(px(6.0))
            .py(px(1.5))
            .bg(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.08));
    };
    let (row_bg, word_bg, marker_fg) = diff_line_colors(line.kind, is_dark);
    let lineno = if is_left {
        line.old_line_no
    } else {
        line.new_line_no
    };
    let lineno_txt = lineno
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".to_string());
    let prefix = match line.kind {
        DiffLineKind::Added => "+",
        DiffLineKind::Removed => "-",
        _ => " ",
    };
    let gutter_fg = TdesktopThemePalette::rgba_with_alpha(palette.text_secondary, 0.72);

    div()
        .flex_1()
        .min_w(px(0.0))
        .px(px(6.0))
        .py(px(1.5))
        .when_some(row_bg, |el, c| el.bg(c))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(5.0))
        .text_size(px(11.5))
        .line_height(px(17.0))
        .child(div().flex_shrink_0().text_color(gutter_fg).child(lineno_txt))
        .child(
            div()
                .w(px(9.0))
                .flex_shrink_0()
                .font_weight(FontWeight::BOLD)
                .text_color(marker_fg)
                .child(prefix),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_color(rgb(palette.text_primary))
                .child(build_diff_styled_text(line, word_bg)),
        )
}

// ---------------------------------------------------------------------------
// Native ```ui Outline Card Parser & Renderer (All 18 Primitives)
// ---------------------------------------------------------------------------

/// Semantic color tone supported by native ```` ```ui ```` outline cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum UiTone {
    #[default]
    Default,
    Accent,
    Muted,
    Success,
    Warning,
    Danger,
}

impl UiTone {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "neutral" => Some(Self::Default),
            "accent" | "primary" | "info" => Some(Self::Accent),
            "muted" | "secondary" | "dim" => Some(Self::Muted),
            "success" | "ok" | "green" => Some(Self::Success),
            "warning" | "warn" | "amber" => Some(Self::Warning),
            "danger" | "error" | "red" => Some(Self::Danger),
            _ => None,
        }
    }

    pub fn color(self, palette: &TdesktopThemePalette) -> Rgba {
        let is_dark = palette.mode.is_dark();
        match self {
            Self::Default => rgb(palette.text_primary),
            Self::Accent => rgb(palette.accent),
            Self::Muted => rgb(palette.text_secondary),
            Self::Success => rgb(if is_dark { 0x4ADE80 } else { 0x15803D }),
            Self::Warning => rgb(if is_dark { 0xFBBF24 } else { 0xB45309 }),
            Self::Danger => rgb(if is_dark { 0xF87171 } else { 0xDC2626 }),
        }
    }
}

/// All 18 native UI outline primitives supported inside ```` ```ui ```` code fences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiPrimitiveKind {
    Row,
    Col,
    Box,
    Screen,
    Phone,
    Arrow,
    Title,
    Text,
    Item,
    Kv,
    Say,
    Tools,
    From,
    Toggle,
    Button,
    Field,
    Chips,
    Rule,
}

impl UiPrimitiveKind {
    /// Parses a directive keyword into one of the 18 [`UiPrimitiveKind`] primitives.
    pub fn parse(keyword: &str) -> Option<Self> {
        match keyword.trim().to_ascii_lowercase().as_str() {
            "row" => Some(Self::Row),
            "col" => Some(Self::Col),
            "box" => Some(Self::Box),
            "screen" => Some(Self::Screen),
            "phone" => Some(Self::Phone),
            "arrow" => Some(Self::Arrow),
            "title" => Some(Self::Title),
            "text" => Some(Self::Text),
            "item" => Some(Self::Item),
            "kv" => Some(Self::Kv),
            "say" => Some(Self::Say),
            "tools" => Some(Self::Tools),
            "from" => Some(Self::From),
            "toggle" => Some(Self::Toggle),
            "button" => Some(Self::Button),
            "field" => Some(Self::Field),
            "chips" => Some(Self::Chips),
            "rule" => Some(Self::Rule),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Row => "row",
            Self::Col => "col",
            Self::Box => "box",
            Self::Screen => "screen",
            Self::Phone => "phone",
            Self::Arrow => "arrow",
            Self::Title => "title",
            Self::Text => "text",
            Self::Item => "item",
            Self::Kv => "kv",
            Self::Say => "say",
            Self::Tools => "tools",
            Self::From => "from",
            Self::Toggle => "toggle",
            Self::Button => "button",
            Self::Field => "field",
            Self::Chips => "chips",
            Self::Rule => "rule",
        }
    }
}

/// Structured node in a parsed ```` ```ui ```` outline tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiNode {
    pub kind: UiPrimitiveKind,
    pub label: String,
    pub value: Option<String>,
    pub tone: UiTone,
    pub active: bool,
    pub children: Vec<UiNode>,
}

/// Non-panicking error returned when a ```` ```ui ```` outline violates caps or syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiParseError {
    EmptyOutline,
    TooManyLines { actual: usize, max: usize },
    MaxDepthExceeded { depth: usize, max_depth: usize },
    MalformedLine { line_no: usize, reason: String },
}

impl std::fmt::Display for UiParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyOutline => write!(f, "UI outline is empty"),
            Self::TooManyLines { actual, max } => {
                write!(f, "UI outline has {actual} lines (cap {max})")
            }
            Self::MaxDepthExceeded { depth, max_depth } => {
                write!(f, "UI outline depth {depth} exceeds cap {max_depth}")
            }
            Self::MalformedLine { line_no, reason } => {
                write!(f, "UI outline line {line_no}: {reason}")
            }
        }
    }
}

/// Validated native ```` ```ui ```` outline card AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiOutlineCard {
    pub nodes: Vec<UiNode>,
    pub line_count: usize,
    pub max_depth_seen: usize,
}

/// Parses a ```` ```ui ```` fence body into a [`UiOutlineCard`].
///
/// Enforces strict caps (`UI_OUTLINE_MAX_LINES = 120`, `UI_OUTLINE_MAX_DEPTH = 4`)
/// and never panics on malformed input.
pub fn parse_ui_outline(source: &str) -> Result<UiOutlineCard, UiParseError> {
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();
    if raw_lines.len() > UI_OUTLINE_MAX_LINES {
        return Err(UiParseError::TooManyLines {
            actual: raw_lines.len(),
            max: UI_OUTLINE_MAX_LINES,
        });
    }

    let mut stack: Vec<(usize, UiNode)> = Vec::new();
    let mut roots: Vec<UiNode> = Vec::new();
    let mut non_empty_lines = 0usize;
    let mut max_depth_seen = 0usize;

    for (idx, raw_line) in raw_lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        non_empty_lines += 1;

        let indent_spaces = count_indent_spaces(raw_line);
        let depth = indent_spaces / 2;
        if depth > UI_OUTLINE_MAX_DEPTH {
            return Err(UiParseError::MaxDepthExceeded {
                depth,
                max_depth: UI_OUTLINE_MAX_DEPTH,
            });
        }
        if depth > max_depth_seen {
            max_depth_seen = depth;
        }

        let node = parse_ui_node_line(idx + 1, trimmed)?;

        while let Some((top_depth, _)) = stack.last() {
            if *top_depth >= depth {
                if let Some((_, finished)) = stack.pop() {
                    attach_ui_node(&mut stack, &mut roots, finished);
                }
            } else {
                break;
            }
        }
        stack.push((depth, node));
    }

    while let Some((_, finished)) = stack.pop() {
        attach_ui_node(&mut stack, &mut roots, finished);
    }

    if non_empty_lines == 0 || roots.is_empty() {
        return Err(UiParseError::EmptyOutline);
    }

    Ok(UiOutlineCard {
        nodes: roots,
        line_count: non_empty_lines,
        max_depth_seen,
    })
}

fn count_indent_spaces(line: &str) -> usize {
    let mut spaces = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => spaces += 1,
            '\t' => spaces += 2,
            _ => break,
        }
    }
    spaces
}

fn attach_ui_node(stack: &mut [(usize, UiNode)], roots: &mut Vec<UiNode>, node: UiNode) {
    if let Some((_, parent)) = stack.last_mut() {
        parent.children.push(node);
    } else {
        roots.push(node);
    }
}

fn parse_ui_node_line(line_no: usize, trimmed: &str) -> Result<UiNode, UiParseError> {
    let (head, rest) = match trimmed.find(|c: char| c.is_whitespace() || c == ':') {
        Some(pos) => {
            let kw = trimmed[..pos].trim();
            let tail = trimmed[pos..].trim_start_matches(':').trim();
            (kw, tail)
        }
        None => (trimmed, ""),
    };

    let Some(kind) = UiPrimitiveKind::parse(head) else {
        return Err(UiParseError::MalformedLine {
            line_no,
            reason: format!("unknown primitive `{head}`"),
        });
    };

    let mut tone = UiTone::Default;
    let mut active = false;
    let mut label_parts: Vec<&str> = Vec::new();
    for part in rest.split_whitespace() {
        if let Some(val) = part.strip_prefix("tone=") {
            if let Some(parsed) = UiTone::parse(val) {
                tone = parsed;
                continue;
            }
        }
        if part.eq_ignore_ascii_case("on") || part.eq_ignore_ascii_case("active=true") {
            if matches!(kind, UiPrimitiveKind::Toggle | UiPrimitiveKind::Button) {
                active = true;
                continue;
            }
        }
        if part.eq_ignore_ascii_case("off") || part.eq_ignore_ascii_case("active=false") {
            if matches!(kind, UiPrimitiveKind::Toggle) {
                active = false;
                continue;
            }
        }
        label_parts.push(part);
    }

    let joined = label_parts.join(" ");
    let (label, value) = if matches!(kind, UiPrimitiveKind::Kv | UiPrimitiveKind::Field) {
        if let Some((k, v)) = joined.split_once('=') {
            (k.trim().to_string(), Some(v.trim().to_string()))
        } else if let Some((k, v)) = joined.split_once(':') {
            (k.trim().to_string(), Some(v.trim().to_string()))
        } else {
            (joined, None)
        }
    } else {
        (joined, None)
    };

    Ok(UiNode {
        kind,
        label,
        value,
        tone,
        active,
        children: Vec::new(),
    })
}

/// Renders a native ```` ```ui ```` outline fence, degrading gracefully to a safe fallback preview
/// if line count exceeds 120, nesting exceeds 4, or syntax is malformed.
pub fn render_ui_card(source: &str, palette: &TdesktopThemePalette) -> Div {
    let is_dark = palette.mode.is_dark();
    let card_bg = if is_dark { rgb(0x16171B) } else { rgb(0xF8FAFC) };
    let border = TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.55);

    match parse_ui_outline(source) {
        Ok(outline) => {
            let mut body = div()
                .w_full()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(card_bg)
                .border_1()
                .border_color(border)
                .flex()
                .flex_col()
                .gap(px(6.0));
            for node in &outline.nodes {
                body = body.child(render_ui_node(node, 0, palette));
            }
            body
        }
        Err(err) => {
            let preview: String = source
                .lines()
                .take(CODE_COLLAPSE_PREVIEW_LINES)
                .collect::<Vec<_>>()
                .join("\n");
            div()
                .w_full()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(card_bg)
                .border_1()
                .border_color(border)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(UiTone::Warning.color(palette))
                        .child(format!("UI outline fallback ({err})")),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(palette.text_secondary))
                        .child(preview),
                )
        }
    }
}

fn render_ui_node(node: &UiNode, depth: usize, palette: &TdesktopThemePalette) -> Div {
    let is_dark = palette.mode.is_dark();
    let surface_bg = if is_dark { rgb(0x1F2026) } else { rgb(0xFFFFFF) };
    let border = TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.50);
    let tone_color = node.tone.color(palette);
    let muted = rgb(palette.text_secondary);

    let mut el = match node.kind {
        UiPrimitiveKind::Row => div().w_full().flex().flex_row().flex_wrap().items_center().gap(px(8.0)),
        UiPrimitiveKind::Col => div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(5.0)),
        UiPrimitiveKind::Box => div()
            .w_full()
            .p(px(8.0))
            .rounded(px(8.0))
            .bg(surface_bg)
            .border_1()
            .border_color(border)
            .flex()
            .flex_col()
            .gap(px(5.0))
            .when(!node.label.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tone_color)
                        .child(node.label.clone()),
                )
            }),
        UiPrimitiveKind::Screen => div()
            .w_full()
            .p(px(10.0))
            .rounded(px(10.0))
            .bg(surface_bg)
            .border_1()
            .border_color(border)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .pb(px(4.0))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tone_color)
                            .child(if node.label.is_empty() {
                                "Screen".to_string()
                            } else {
                                node.label.clone()
                            }),
                    )
                    .child(div().text_size(px(10.0)).text_color(muted).child("● ● ●")),
            ),
        UiPrimitiveKind::Phone => div()
            .w(px(260.0))
            .p(px(10.0))
            .rounded(px(18.0))
            .bg(surface_bg)
            .border_2()
            .border_color(border)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .when(!node.label.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tone_color)
                        .child(node.label.clone()),
                )
            }),
        UiPrimitiveKind::Arrow => div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(tone_color)
            .child(if node.label.is_empty() {
                "→".to_string()
            } else {
                format!("→ {}", node.label)
            }),
        UiPrimitiveKind::Title => div()
            .text_size(px(13.5))
            .font_weight(FontWeight::BOLD)
            .text_color(tone_color)
            .child(node.label.clone()),
        UiPrimitiveKind::Text => div()
            .text_size(px(12.0))
            .text_color(tone_color)
            .child(node.label.clone()),
        UiPrimitiveKind::Item => div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .text_color(tone_color)
            .child(div().text_color(rgb(palette.accent)).child("•"))
            .child(node.label.clone()),
        UiPrimitiveKind::Kv => div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .text_size(px(11.5))
            .child(div().text_color(muted).child(node.label.clone()))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tone_color)
                    .child(node.value.clone().unwrap_or_default()),
            ),
        UiPrimitiveKind::Say => div()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(10.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.12))
            .text_size(px(12.0))
            .text_color(tone_color)
            .child(node.label.clone()),
        UiPrimitiveKind::Tools => div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.24))
            .text_size(px(11.0))
            .text_color(tone_color)
            .child(format!("⚙ {}", node.label)),
        UiPrimitiveKind::From => div()
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(muted)
            .child(format!("From {}", node.label)),
        UiPrimitiveKind::Toggle => div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .text_size(px(12.0))
            .child(div().text_color(tone_color).child(node.label.clone()))
            .child(
                div()
                    .px(px(7.0))
                    .py(px(1.5))
                    .rounded(px(999.0))
                    .bg(if node.active {
                        rgb(palette.accent)
                    } else {
                        TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.40)
                    })
                    .text_size(px(10.0))
                    .text_color(if node.active { rgb(0xFFFFFF) } else { muted })
                    .child(if node.active { "ON" } else { "OFF" }),
            ),
        UiPrimitiveKind::Button => div()
            .px(px(10.0))
            .py(px(4.5))
            .rounded(px(7.0))
            .bg(if node.active || matches!(node.tone, UiTone::Accent) {
                rgb(palette.accent)
            } else {
                TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.30)
            })
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if node.active || matches!(node.tone, UiTone::Accent) {
                rgb(0xFFFFFF)
            } else {
                tone_color
            })
            .child(node.label.clone()),
        UiPrimitiveKind::Field => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(div().text_size(px(10.5)).text_color(muted).child(node.label.clone()))
            .child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(surface_bg)
                    .border_1()
                    .border_color(border)
                    .text_size(px(11.5))
                    .text_color(tone_color)
                    .child(node.value.clone().unwrap_or_else(|| "…".to_string())),
            ),
        UiPrimitiveKind::Chips => {
            let mut row = div().flex().flex_row().flex_wrap().gap(px(4.0));
            for chip in node.label.split([',', '|']).map(str::trim).filter(|s| !s.is_empty()) {
                row = row.child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.14))
                        .text_size(px(10.5))
                        .text_color(tone_color)
                        .child(chip.to_string()),
                );
            }
            row
        }
        UiPrimitiveKind::Rule => div()
            .w_full()
            .h(px(1.0))
            .my(px(3.0))
            .bg(border),
    };

    if depth < UI_OUTLINE_MAX_DEPTH {
        for child in &node.children {
            el = el.child(render_ui_node(child, depth + 1, palette));
        }
    }
    el
}

// ---------------------------------------------------------------------------
// Unified Fenced Code Block Card Renderer (consumed by entities_render.rs)
// ---------------------------------------------------------------------------

/// Renders a fenced code block with lazy 128-line syntax highlighting, line number gutter,
/// collapse threshold (`CODE_COLLAPSE_THRESHOLD_LINES`), copy button, diff card auto-detection,
/// and native ```` ```ui ```` outline cards.
#[allow(clippy::too_many_arguments)]
pub fn render_code_block<V: 'static>(
    msg_id: u64,
    block_idx: usize,
    language: &str,
    code: &str,
    is_expanded: bool,
    is_copied: bool,
    allow_copy: bool,
    palette: &TdesktopThemePalette,
    copy_label: String,
    copied_label: String,
    cx: &mut Context<V>,
    on_copy: impl Fn(&mut V, String, &mut Context<V>) + Clone + 'static,
    on_toggle_expand: impl Fn(&mut V, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let normalized = code.replace("\r\n", "\n").replace('\r', "\n");
    let is_dark = palette.mode.is_dark();
    let is_apple = palette.is_apple_style();
    let ob = palette.openbot_palette();

    let block_bg: Rgba = if is_apple {
        if is_dark { rgb(0x141414) } else { rgb(0xF8F8FA) }
    } else {
        rgb(palette.code_bg)
    };
    let block_border: Rgba = if is_apple {
        ob.border_hairline()
    } else {
        TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.55)
    };
    let hdr_bg: Rgba = if is_apple {
        if is_dark { rgb(0x212121) } else { rgb(0xECECEE) }
    } else {
        TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.35)
    };
    let hdr_fg: Rgba = if is_apple {
        ob.text_muted()
    } else {
        rgb(palette.text_secondary)
    };
    let copy_fg: Rgba = if is_apple {
        if is_copied { ob.success() } else { ob.text_muted() }
    } else {
        rgb(palette.accent)
    };
    let copy_hover: Rgba = if is_apple {
        ob.hover()
    } else {
        TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.18)
    };

    let syntax_lang = SyntaxLanguage::from_fence(language);
    let lang_badge = if matches!(syntax_lang, SyntaxLanguage::PlainText) && !language.trim().is_empty() {
        language.trim().to_string()
    } else {
        syntax_lang.display_label().to_string()
    };

    let code_copy = normalized.clone();
    let header = div()
        .h(px(if is_apple { 32.0 } else { 28.0 }))
        .flex()
        .items_center()
        .justify_between()
        .px(px(12.0))
        .bg(hdr_bg)
        .border_b_1()
        .border_color(block_border)
        .child(
            div()
                .text_size(px(if is_apple { 12.5 } else { 11.5 }))
                .font_weight(FontWeight::MEDIUM)
                .text_color(hdr_fg)
                .child(lang_badge),
        )
        .when(allow_copy, |el| {
            let on_copy = on_copy.clone();
            el.child(
                div()
                    .id(SharedString::from(format!("copy-code-{msg_id}-{block_idx}")))
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(7.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(copy_hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        on_copy(this, code_copy.clone(), cx);
                    }))
                    .child(super::openbot_stage_chrome::openbot_stage_icon(
                        if is_copied {
                            super::openbot_stage_chrome::OpenBotStageIcon::Check
                        } else {
                            super::openbot_stage_chrome::OpenBotStageIcon::Copy
                        },
                        12.5,
                        copy_fg,
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(copy_fg)
                            .child(if is_copied { copied_label } else { copy_label }),
                    ),
            )
        });

    // 1. Native ```ui outline card
    if matches!(syntax_lang, SyntaxLanguage::Ui) {
        return div()
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .my(px(4.0))
            .rounded(px(if is_apple { 10.0 } else { 8.0 }))
            .bg(block_bg)
            .border_1()
            .border_color(block_border)
            .overflow_hidden()
            .child(header)
            .child(div().p(px(8.0)).child(render_ui_card(&normalized, palette)))
            .into_any_element();
    }

    // 2. Unified/split diff fence card
    if is_diff_fence(language, &normalized) {
        return div()
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .my(px(4.0))
            .rounded(px(if is_apple { 10.0 } else { 8.0 }))
            .bg(block_bg)
            .border_1()
            .border_color(block_border)
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .p(px(6.0))
                    .child(render_diff_card_from_str(&normalized, DiffViewMode::Unified, palette)),
            )
            .into_any_element();
    }

    // 3. Binary safety check
    if is_binary_text(&normalized) {
        return div()
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(0.0))
            .my(px(4.0))
            .rounded(px(if is_apple { 10.0 } else { 8.0 }))
            .bg(block_bg)
            .border_1()
            .border_color(block_border)
            .overflow_hidden()
            .child(header)
            .child(div().p(px(8.0)).child(render_binary_placeholder(None, palette)))
            .into_any_element();
    }

    // 4. Multi-language 128-line chunked syntax card with line numbers & collapse threshold
    let mut doc = ChunkedSyntaxDoc::new(language, &normalized);
    let collapsible = doc.is_collapsible();
    if is_expanded {
        doc.set_collapsed(false);
    }
    let total_lines = doc.total_lines();
    let visible_end = if doc.is_collapsed {
        doc.max_preview_lines.min(total_lines)
    } else {
        total_lines.min(SYNTAX_CHUNK_LINES)
    };
    let visible = doc.visible_lines(0, visible_end);

    let code_font = if is_apple {
        palette.scaled_px((palette.font_size_px as f32 - 1.0).max(12.5))
    } else {
        palette.scaled_px((palette.font_size_px as f32 - 1.5).max(11.5))
    };
    let gutter_fg = TdesktopThemePalette::rgba_with_alpha(palette.text_secondary, 0.65);

    let mut code_col = div()
        .w_full()
        .min_w(px(0.0))
        .px(px(10.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(1.0));

    for tok_line in &visible {
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(tok_line.spans.len());
        for span in &tok_line.spans {
            if span.start < span.end && span.end <= tok_line.text.len() {
                let mut hs = HighlightStyle::default();
                hs.color = Some(Hsla::from(token_color(span.kind, is_dark)));
                if matches!(span.kind, TokenKind::Keyword) {
                    hs.font_weight = Some(FontWeight::SEMIBOLD);
                }
                highlights.push((span.start..span.end, hs));
            }
        }
        let line_str = SharedString::from(if tok_line.text.is_empty() {
            " ".to_string()
        } else {
            tok_line.text.clone()
        });
        let styled = if highlights.is_empty() {
            StyledText::new(line_str)
        } else {
            StyledText::new(line_str).with_highlights(highlights)
        };
        code_col = code_col.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .text_size(px(code_font))
                .line_height(px(code_font + 5.5))
                .child(
                    div()
                        .w(px(30.0))
                        .flex_shrink_0()
                        .text_color(gutter_fg)
                        .child(format!("{:>3}", tok_line.line_number)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_color(token_color(TokenKind::Plain, is_dark))
                        .child(styled),
                ),
        );
    }

    let hidden_count = total_lines.saturating_sub(visible_end);
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w(px(0.0))
        .my(px(4.0))
        .rounded(px(if is_apple { 10.0 } else { 8.0 }))
        .bg(block_bg)
        .border_1()
        .border_color(block_border)
        .overflow_hidden()
        .child(header)
        .child(code_col)
        .when(collapsible, |el| {
            let toggle_label = if doc.is_collapsed {
                format!("Show more ({hidden_count} hidden lines)")
            } else if total_lines > SYNTAX_CHUNK_LINES {
                format!("Collapse (showing {visible_end}/{total_lines} lines)")
            } else {
                "Collapse".to_string()
            };
            el.child(
                div()
                    .id(SharedString::from(format!("code-expand-{msg_id}-{block_idx}")))
                    .w_full()
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(hdr_bg)
                    .border_t_1()
                    .border_color(block_border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(copy_hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        on_toggle_expand(this, cx);
                    }))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(palette.accent))
                            .child(toggle_label),
                    ),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn lazy_128_line_chunking_handles_50k_lines_without_eager_tokenization() {
        let mut big = String::with_capacity(50_500 * 32);
        for i in 0..50_500 {
            big.push_str(&format!("pub fn row_{i}(x: usize) -> usize {{ x + {i} }}\n"));
        }
        let mut doc = ChunkedSyntaxDoc::new("rust", &big);
        assert!(doc.total_lines() >= 50_500);
        assert_eq!(doc.cached_chunk_count(), 0);
        assert!(doc.is_collapsed);

        let first_page = doc.visible_lines(0, 40);
        assert_eq!(first_page.len(), 40);
        assert_eq!(doc.cached_chunk_count(), 1);
        assert!(first_page[0].spans.iter().any(|s| s.kind == TokenKind::Keyword));

        let deep_page = doc.visible_lines(40_000, 40_032);
        assert_eq!(deep_page.len(), 32);
        assert_eq!(deep_page[0].line_number, 40_001);
        assert_eq!(doc.cached_chunk_count(), 2);
    }

    #[std::prelude::v1::test]
    fn multi_language_tokenizer_identifies_core_token_kinds() {
        let rust = tokenize_line(SyntaxLanguage::Rust, 1, "pub fn sum(a: u64) -> u64 { a + 42 } // ok");
        assert!(rust.spans.iter().any(|s| s.kind == TokenKind::Keyword));
        assert!(rust.spans.iter().any(|s| s.kind == TokenKind::Type));
        assert!(rust.spans.iter().any(|s| s.kind == TokenKind::Number));
        assert!(rust.spans.iter().any(|s| s.kind == TokenKind::Comment));

        let py = tokenize_line(SyntaxLanguage::Python, 1, "def greet(): return \"hi\" # comment");
        assert!(py.spans.iter().any(|s| s.kind == TokenKind::Keyword));
        assert!(py.spans.iter().any(|s| s.kind == TokenKind::String));
        assert!(py.spans.iter().any(|s| s.kind == TokenKind::Comment));

        let sql = tokenize_line(SyntaxLanguage::Sql, 1, "SELECT id FROM billing_plans -- list");
        assert!(sql.spans.iter().any(|s| s.kind == TokenKind::Keyword));
        assert!(sql.spans.iter().any(|s| s.kind == TokenKind::Comment));
    }

    #[std::prelude::v1::test]
    fn word_level_unified_and_split_diff_highlights_changes_and_binary_safety() {
        let raw = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 pub fn greet() {
-    let count = 10;
+    let count = 42;
 }";
        let mut doc = parse_unified_diff(raw);
        assert!(!doc.is_binary);
        assert_eq!(doc.added_count, 1);
        assert_eq!(doc.removed_count, 1);

        let visible = doc.visible_diff_lines(0, 20);
        let removed = visible.iter().find(|l| l.kind == DiffLineKind::Removed);
        let added = visible.iter().find(|l| l.kind == DiffLineKind::Added);
        assert!(removed.is_some_and(|l| l.word_spans.iter().any(|w| w.changed)));
        assert!(added.is_some_and(|l| l.word_spans.iter().any(|w| w.changed)));

        let split = build_split_diff_rows(&visible);
        assert!(split.iter().any(|r| r.left.is_some() && r.right.is_some()));

        assert!(is_binary_bytes(&[0x89, 0x50, 0x4E, 0x47, 0x00, 0xFF]));
        let bin_doc = parse_unified_diff("Binary files a/logo.png and b/logo.png differ");
        assert!(bin_doc.is_binary);
    }

    #[std::prelude::v1::test]
    fn ui_outline_supports_all_18_primitives_and_enforces_120_line_and_4_depth_caps() {
        let valid = "\
screen Fabushi Workspace tone=accent
  row
    col
      box Summary
        title Release Gate
        text All checks passing tone=success
        item Guardrails green
        kv Status=Ready
        say Ship when ready
        tools cargo check
        from verifier
        toggle Auto-Accept on
        button Publish tone=accent
        field Tag=v1.0
        chips Rust, GPUI, Fast
        rule
    phone Mobile Preview
      arrow Sync";
        let parsed = parse_ui_outline(valid).expect("valid 18-primitive outline");
        assert!(parsed.line_count >= 18);
        assert!(parsed.max_depth_seen <= UI_OUTLINE_MAX_DEPTH);

        let too_many_lines = (0..125).map(|i| format!("text line {i}")).collect::<Vec<_>>().join("\n");
        assert!(matches!(
            parse_ui_outline(&too_many_lines),
            Err(UiParseError::TooManyLines { actual: 125, max: 120 })
        ));

        let too_deep = "box L0\n  box L1\n    box L2\n      box L3\n        box L4\n          text L5";
        assert!(matches!(
            parse_ui_outline(too_deep),
            Err(UiParseError::MaxDepthExceeded { depth: 5, max_depth: 4 })
        ));
    }
}
