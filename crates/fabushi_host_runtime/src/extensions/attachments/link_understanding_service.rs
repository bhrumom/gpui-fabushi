use std::collections::HashSet;

pub const DEFAULT_LINK_TIMEOUT_SECONDS: u64 = 30;
pub const DEFAULT_MAX_LINKS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkUnderstandingModelConfig {
    pub command: String,
    pub args: Vec<String>,
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkUnderstandingConfig {
    pub enabled: bool,
    pub max_links: Option<usize>,
    pub timeout_seconds: Option<u64>,
    pub models: Vec<LinkUnderstandingModelConfig>,
}

impl Default for LinkUnderstandingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_links: Some(DEFAULT_MAX_LINKS),
            timeout_seconds: Some(DEFAULT_LINK_TIMEOUT_SECONDS),
            models: Vec::new(),
        }
    }
}


pub fn is_blocked_link_host(host: &str) -> bool {
    let lower = host.trim().to_lowercase();
    lower == "localhost"
        || lower == "127.0.0.1"
        || lower == "::1"
        || lower == "0.0.0.0"
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
}

/// Finds spans `[start, end]` of markdown inline links `[...](...)` to exclude citations.
pub fn find_markdown_link_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i;
            let mut j = i + 1;
            let mut depth = 1;
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'[' {
                    depth += 1;
                } else if bytes[j] == b']' {
                    depth -= 1;
                }
                j += 1;
            }
            if depth == 0 && j < bytes.len() && bytes[j] == b'(' {
                let mut k = j + 1;
                while k < bytes.len() && bytes[k] != b')' {
                    k += 1;
                }
                if k < bytes.len() && bytes[k] == b')' {
                    spans.push((start, k + 1));
                    i = k + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    spans
}


