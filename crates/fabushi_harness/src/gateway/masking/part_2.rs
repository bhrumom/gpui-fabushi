use super::*;

pub(super) fn detect_luhn_cards(text: &str, out: &mut Vec<DetectedSpan>) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        if i > 0 && (bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.') {
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            continue;
        }
        let start = i;
        let mut digits = Vec::<u8>::new();
        let mut cursor = i;
        let mut last_sep = false;
        while cursor < bytes.len() {
            let b = bytes[cursor];
            if b.is_ascii_digit() {
                digits.push(b - b'0');
                last_sep = false;
                cursor += 1;
            } else if (b == b'-' || b == b' ')
                && !last_sep
                && cursor + 1 < bytes.len()
                && bytes[cursor + 1].is_ascii_digit()
                && digits.len() < 19
            {
                last_sep = true;
                cursor += 1;
            } else {
                break;
            }
        }
        let end = cursor;
        if (end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.'))
            || !(13..=19).contains(&digits.len())
        {
            i = end.max(i + 1);
            continue;
        }
        let all_equal = digits.windows(2).all(|w| w[0] == w[1]);
        if !all_equal && passes_luhn(&digits) {
            out.push(DetectedSpan {
                kind: "card_number",
                start,
                end,
            });
        }
        i = end.max(i + 1);
    }
}

pub(super) fn passes_luhn(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut v = d as u32;
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    sum % 10 == 0
}

pub(super) fn detect_custom_words(
    text: &str,
    custom_words: &[String],
    out: &mut Vec<DetectedSpan>,
) {
    let mut sorted: Vec<&str> = custom_words
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .collect();
    sorted.sort_by(|a, b| b.len().cmp(&a.len()));
    for word in sorted {
        let mut start_from = 0usize;
        while let Some(rel) = text[start_from..].find(word) {
            let start = start_from + rel;
            let end = start + word.len();
            out.push(DetectedSpan {
                kind: "custom_word",
                start,
                end,
            });
            start_from = end;
        }
    }
}
