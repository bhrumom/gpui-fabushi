//! UTF-16 surrogate-safe long-message preview truncation helper used by `stage_bubble.rs`.

pub const LONG_MESSAGE_CHARACTERS: usize = 3_000;
pub const MESSAGE_PREVIEW_CHARACTERS: usize = 3_000;
pub const MESSAGE_PREVIEW_NEWLINE_FLOOR: usize = 1_500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePreviewResult {
    pub collapsed: bool,
    pub preview_text: String,
    pub preview_utf16_len: usize,
    pub full_utf16_len: usize,
    pub surrogate_valid: bool,
    pub show_more_available: bool,
}

fn verify_utf16_surrogate_pairs(text: &str) -> bool {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..=0xDBFF).contains(&u) {
            if i + 1 >= units.len() || !(0xDC00..=0xDFFF).contains(&units[i + 1]) {
                return false;
            }
            i += 2;
            continue;
        }
        if (0xDC00..=0xDFFF).contains(&u) {
            return false;
        }
        i += 1;
    }
    true
}

/// Computes a surrogate-safe long-message preview without splitting multi-byte UTF-8 or UTF-16 pairs.
pub fn compute_message_preview(text: &str, streaming: bool, expanded: bool) -> MessagePreviewResult {
    let full_utf16_len: usize = text.chars().map(char::len_utf16).sum();
    let over_threshold = full_utf16_len > LONG_MESSAGE_CHARACTERS;
    if streaming || expanded || !over_threshold {
        return MessagePreviewResult {
            collapsed: false,
            preview_text: text.to_string(),
            preview_utf16_len: full_utf16_len,
            full_utf16_len,
            surrogate_valid: verify_utf16_surrogate_pairs(text),
            show_more_available: !streaming && over_threshold,
        };
    }

    let mut u16_acc = 0usize;
    let mut cut_byte = 0usize;
    let mut last_newline: Option<(usize, usize)> = None;
    for (byte_idx, ch) in text.char_indices() {
        let w = ch.len_utf16();
        if u16_acc + w > MESSAGE_PREVIEW_CHARACTERS {
            break;
        }
        if ch == '\n' {
            last_newline = Some((byte_idx, u16_acc));
        }
        u16_acc += w;
        cut_byte = byte_idx + ch.len_utf8();
    }

    let (final_byte, final_u16) = match last_newline {
        Some((nl_byte, nl_u16)) if nl_u16 > MESSAGE_PREVIEW_NEWLINE_FLOOR => (nl_byte, nl_u16),
        _ => (cut_byte, u16_acc),
    };

    let preview_text = text[..final_byte].to_string();
    let surrogate_valid = verify_utf16_surrogate_pairs(&preview_text);
    MessagePreviewResult {
        collapsed: true,
        preview_text,
        preview_utf16_len: final_u16,
        full_utf16_len,
        surrogate_valid,
        show_more_available: true,
    }
}
