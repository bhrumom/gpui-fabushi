//! UAX #29 RichText Grapheme Counter, Limits & UTF-8 Byte-Offset Facet Engine (`BSKY-F05`).

use unicode_segmentation::UnicodeSegmentation;

use crate::error::{AtprotoError, Result};
use crate::lexicon::app_bsky::richtext::{ByteSlice, Facet, FacetFeature};
use crate::syntax::{Did, Handle};

/// Canonical `app.bsky.feed.post` maximum UTF-8 byte length (`3000`).
pub const POST_MAX_BYTES: usize = 3_000;

/// Canonical `app.bsky.feed.post` maximum UAX #29 extended grapheme cluster count (`300`).
pub const POST_MAX_GRAPHEMES: usize = 300;

/// Canonical `app.bsky.richtext.facet#tag` maximum UTF-8 byte length (`640`).
pub const TAG_MAX_BYTES: usize = 640;

/// Canonical `app.bsky.richtext.facet#tag` maximum UAX #29 extended grapheme cluster count (`64`).
pub const TAG_MAX_GRAPHEMES: usize = 64;

/// Maximum URL byte length accepted when auto-extracting link facets.
const MAX_URL_BYTES: usize = 2_048;

/// Unresolved `@handle` mention discovered during RichText facet scanning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FacetMentionDraft {
    pub index: ByteSlice,
    pub handle: Handle,
}

/// Detailed extraction result containing resolved [`Facet`]s and any unresolved [`FacetMentionDraft`]s.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ExtractedFacets {
    pub facets: Vec<Facet>,
    pub unresolved_mentions: Vec<FacetMentionDraft>,
}

/// Counts Unicode UAX #29 extended grapheme clusters in `text`.
#[inline]
pub fn grapheme_len(text: &str) -> usize {
    text.graphemes(true).count()
}

/// Validates `text` against BOTH UTF-8 byte length (`max_bytes`) AND UAX #29 extended
/// grapheme cluster count (`max_graphemes`).
pub fn validate_text_limits(text: &str, max_bytes: usize, max_graphemes: usize) -> Result<()> {
    if text.len() > max_bytes {
        return Err(AtprotoError::RichText(format!(
            "text UTF-8 byte length {} exceeds maximum {max_bytes} bytes",
            text.len()
        )));
    }
    let graphemes = grapheme_len(text);
    if graphemes > max_graphemes {
        return Err(AtprotoError::RichText(format!(
            "text grapheme length {graphemes} exceeds maximum {max_graphemes} graphemes"
        )));
    }
    Ok(())
}

/// Validates Bluesky post text (`<= 3000` UTF-8 bytes AND `<= 300` UAX #29 graphemes).
pub fn validate_post_text(text: &str) -> Result<()> {
    validate_text_limits(text, POST_MAX_BYTES, POST_MAX_GRAPHEMES)
}

/// Slices `text` by an exact UTF-8 [`ByteSlice`], rejecting out-of-bounds, inverted,
/// or mid-UTF-8-codepoint-boundary offsets.
pub fn slice_facet_text<'a>(text: &'a str, index: &ByteSlice) -> Result<&'a str> {
    if index.byte_start >= index.byte_end {
        return Err(AtprotoError::RichText(format!(
            "invalid facet byte range: byteStart ({}) must be < byteEnd ({})",
            index.byte_start, index.byte_end
        )));
    }
    if index.byte_end > text.len() {
        return Err(AtprotoError::RichText(format!(
            "facet byteEnd ({}) exceeds text UTF-8 byte length ({})",
            index.byte_end,
            text.len()
        )));
    }
    if !text.is_char_boundary(index.byte_start) {
        return Err(AtprotoError::RichText(format!(
            "facet byteStart ({}) is not a valid UTF-8 char boundary",
            index.byte_start
        )));
    }
    if !text.is_char_boundary(index.byte_end) {
        return Err(AtprotoError::RichText(format!(
            "facet byteEnd ({}) is not a valid UTF-8 char boundary",
            index.byte_end
        )));
    }
    Ok(&text[index.byte_start..index.byte_end])
}

/// Validates all facets against `text` (exact UTF-8 byte boundaries, non-empty features,
/// and per-feature DID / URI / hashtag length & syntax rules).
pub fn validate_facets(text: &str, facets: &[Facet]) -> Result<()> {
    for facet in facets {
        let _ = slice_facet_text(text, &facet.index)?;
        facet.validate()?;
    }
    Ok(())
}

/// Extracts link (`http(s)://...`) and hashtag (`#tag`) facets with exact UTF-8 byte offsets.
///
/// Mentions (`@handle.domain`) require DID resolution; use [`extract_facets_with_resolver`]
/// or [`extract_facets_detailed`] to resolve handles to `FacetFeature::Mention` or inspect
/// [`FacetMentionDraft`]s.
pub fn extract_facets(text: &str) -> Vec<Facet> {
    extract_facets_with_resolver(text, |_| None)
}

/// Extracts all unresolved `@handle.domain` mention drafts with exact UTF-8 byte offsets.
pub fn extract_mention_drafts(text: &str) -> Vec<FacetMentionDraft> {
    extract_facets_detailed(text, |_| None).unresolved_mentions
}

/// Extracts mentions (resolved via `resolve_handle`), links, and hashtags with exact UTF-8 byte offsets.
pub fn extract_facets_with_resolver<F>(text: &str, resolve_handle: F) -> Vec<Facet>
where
    F: FnMut(&Handle) -> Option<Did>,
{
    extract_facets_detailed(text, resolve_handle).facets
}

/// Extracts facets and captures any valid `@handle` mentions that `resolve_handle` did not resolve.
pub fn extract_facets_detailed<F>(text: &str, mut resolve_handle: F) -> ExtractedFacets
where
    F: FnMut(&Handle) -> Option<Did>,
{
    let mut out = ExtractedFacets::default();
    let mut pos = 0usize;

    while pos < text.len() {
        let rest = &text[pos..];
        let prev = text[..pos].chars().next_back();

        if (rest.starts_with("https://") || rest.starts_with("http://"))
            && prev.is_none_or(|c| !c.is_ascii_alphanumeric())
            && let Some((byte_end, uri)) = scan_url(rest, pos)
        {
            out.facets.push(Facet {
                index: ByteSlice::new(pos, byte_end),
                features: vec![FacetFeature::Link { uri }],
            });
            pos = byte_end;
            continue;
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };

        if ch == '@'
            && prev.is_none_or(|c| {
                !c.is_ascii_alphanumeric() && !matches!(c, '_' | '.' | '-' | '$' | '@')
            })
            && let Some((byte_end, handle)) = scan_mention(rest, pos)
        {
            let index = ByteSlice::new(pos, byte_end);
            if let Some(did) = resolve_handle(&handle) {
                out.facets.push(Facet {
                    index,
                    features: vec![FacetFeature::Mention { did }],
                });
            } else {
                out.unresolved_mentions
                    .push(FacetMentionDraft { index, handle });
            }
            pos = byte_end;
            continue;
        }

        if (ch == '#' || ch == '＃')
            && prev.is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '/' | '#' | '&'))
            && let Some((byte_end, tag)) = scan_hashtag(rest, pos, ch.len_utf8())
        {
            out.facets.push(Facet {
                index: ByteSlice::new(pos, byte_end),
                features: vec![FacetFeature::Tag { tag }],
            });
            pos = byte_end;
            continue;
        }

        pos += ch.len_utf8();
    }

    out
}

fn scan_url(rest: &str, start_pos: usize) -> Option<(usize, String)> {
    let raw_end = rest
        .char_indices()
        .find(|(_, c)| {
            c.is_whitespace() || !c.is_ascii() || c.is_ascii_control() || matches!(c, '<' | '>' | '"')
        })
        .map_or(rest.len(), |(idx, _)| idx);

    let mut slice = &rest[..raw_end];
    loop {
        let trimmed = slice.trim_end_matches(|c: char| {
            matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"')
        });
        let next = if let Some(stripped) = trimmed.strip_suffix(')') {
            let opens = stripped.bytes().filter(|&b| b == b'(').count();
            let closes = stripped.bytes().filter(|&b| b == b')').count();
            if closes >= opens { stripped } else { trimmed }
        } else if let Some(stripped) = trimmed.strip_suffix(']') {
            let opens = stripped.bytes().filter(|&b| b == b'[').count();
            let closes = stripped.bytes().filter(|&b| b == b']').count();
            if closes >= opens { stripped } else { trimmed }
        } else if let Some(stripped) = trimmed.strip_suffix('}') {
            let opens = stripped.bytes().filter(|&b| b == b'{').count();
            let closes = stripped.bytes().filter(|&b| b == b'}').count();
            if closes >= opens { stripped } else { trimmed }
        } else {
            trimmed
        };
        if next.len() == slice.len() {
            break;
        }
        slice = next;
    }

    if slice.len() > MAX_URL_BYTES {
        return None;
    }
    let after_scheme = slice
        .strip_prefix("https://")
        .or_else(|| slice.strip_prefix("http://"))?;
    let host_port = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    let valid_host = host == "localhost"
        || (host.contains('.')
            && host
                .split('.')
                .all(|lbl| !lbl.is_empty() && lbl.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')));
    if !valid_host {
        return None;
    }
    Some((start_pos + slice.len(), slice.to_owned()))
}

fn scan_mention(rest: &str, start_pos: usize) -> Option<(usize, Handle)> {
    let after_at = &rest[1..];
    let raw_end = after_at
        .char_indices()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-')))
        .map_or(after_at.len(), |(idx, _)| idx);

    let candidate = after_at[..raw_end].trim_end_matches(['.', '-']);
    if candidate.is_empty() {
        return None;
    }
    let handle = Handle::parse(candidate).ok()?;
    Some((start_pos + 1 + candidate.len(), handle))
}

fn is_trailing_tag_punct(c: char) -> bool {
    (c.is_ascii_punctuation() && c != '_')
        || matches!(
            c,
            '。' | '，' | '！' | '？' | '；' | '：' | '、' | '（' | '）' | '【' | '】' | '「' | '」'
                | '『' | '』' | '《' | '》' | '“' | '”' | '‘' | '’' | '…' | '—' | '–' | '·'
        )
}

fn scan_hashtag(rest: &str, start_pos: usize, prefix_len: usize) -> Option<(usize, String)> {
    let after_hash = &rest[prefix_len..];
    let raw_end = after_hash
        .char_indices()
        .find(|(_, c)| {
            c.is_whitespace() || matches!(c, '#' | '＃' | '\u{200B}' | '\u{FEFF}') || c.is_control()
        })
        .map_or(after_hash.len(), |(idx, _)| idx);

    let tag = after_hash[..raw_end].trim_end_matches(is_trailing_tag_punct);
    if tag.is_empty() || tag.len() > TAG_MAX_BYTES || grapheme_len(tag) > TAG_MAX_GRAPHEMES {
        return None;
    }
    // Reject purely numeric or punctuation-only tags (e.g. `#123`, `#2026`, `#123.45`, `#___`).
    if !tag
        .chars()
        .any(|c| !c.is_ascii_digit() && !c.is_ascii_punctuation() && !is_trailing_tag_punct(c))
    {
        return None;
    }
    Some((start_pos + prefix_len + tag.len(), tag.to_owned()))
}
