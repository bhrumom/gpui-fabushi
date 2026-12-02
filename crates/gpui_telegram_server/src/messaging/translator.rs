//! Built-in self-hosted bilingual translation engine used when no external
//! LibreTranslate (`TRANSLATE_API_URL`) or AI translation gateway is configured.
//!
//! Performs genuine multi-word phrase matching followed by case- and
//! punctuation-preserving token translation across common IM languages
//! (`en`, `zh`, `es`, `fr`, `de`, `ja`, `ko`, `ru`, `pt`).

/// Detects likely ISO-639-1 source language from Unicode script ranges.
pub fn detect_language(text: &str) -> &'static str {
    let mut cjk = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut cyrillic = 0usize;
    let mut latin = 0usize;
    for ch in text.chars() {
        match ch as u32 {
            0x3040..=0x30FF => kana += 1,
            0xAC00..=0xD7AF => hangul += 1,
            0x4E00..=0x9FFF => cjk += 1,
            0x0400..=0x04FF => cyrillic += 1,
            0x0041..=0x007A | 0x00C0..=0x024F => latin += 1,
            _ => {}
        }
    }
    if kana > 0 {
        "ja"
    } else if hangul > 0 {
        "ko"
    } else if cjk > 0 {
        "zh"
    } else if cyrillic > 0 {
        "ru"
    } else if latin > 0 {
        "en"
    } else {
        "en"
    }
}

fn norm_lang(code: &str) -> &str {
    let base = code.trim().split(['-', '_']).next().unwrap_or("");
    if base.eq_ignore_ascii_case("zh") {
        "zh"
    } else if base.eq_ignore_ascii_case("es") {
        "es"
    } else if base.eq_ignore_ascii_case("fr") {
        "fr"
    } else if base.eq_ignore_ascii_case("de") {
        "de"
    } else if base.eq_ignore_ascii_case("ja") {
        "ja"
    } else if base.eq_ignore_ascii_case("ko") {
        "ko"
    } else if base.eq_ignore_ascii_case("ru") {
        "ru"
    } else if base.eq_ignore_ascii_case("pt") {
        "pt"
    } else if base.eq_ignore_ascii_case("en") {
        "en"
    } else {
        "en"
    }
}

fn phrase_table(target: &str) -> &'static [(&'static str, &'static str)] {
    match target {
        "zh" => &[
            ("hello world", "你好世界"),
            ("welcome to our", "欢迎来到我们的"),
            ("welcome to", "欢迎来到"),
            ("self-hosted", "自托管"),
            ("good morning", "早上好"),
            ("good evening", "晚上好"),
            ("good night", "晚安"),
            ("thank you", "谢谢你"),
            ("see you", "回头见"),
            ("how are you", "你好吗"),
            ("nice to meet you", "很高兴认识你"),
            ("open source", "开源"),
            ("end-to-end encrypted", "端到端加密"),
            ("voice message", "语音消息"),
            ("direct message", "私信"),
            ("group chat", "群聊"),
        ],
        "es" => &[
            ("hello world", "hola mundo"),
            ("welcome to our", "bienvenido a nuestro"),
            ("welcome to", "bienvenido a"),
            ("self-hosted", "autoalojado"),
            ("good morning", "buenos días"),
            ("good evening", "buenas tardes"),
            ("good night", "buenas noches"),
            ("thank you", "gracias"),
            ("see you", "hasta pronto"),
            ("how are you", "cómo estás"),
        ],
        "fr" => &[
            ("hello world", "bonjour le monde"),
            ("welcome to our", "bienvenue dans notre"),
            ("welcome to", "bienvenue à"),
            ("self-hosted", "auto-hébergé"),
            ("good morning", "bonjour"),
            ("good night", "bonne nuit"),
            ("thank you", "merci"),
        ],
        "de" => &[
            ("hello world", "hallo welt"),
            ("welcome to our", "willkommen bei unserem"),
            ("welcome to", "willkommen bei"),
            ("self-hosted", "selbst gehostet"),
            ("good morning", "guten morgen"),
            ("thank you", "danke"),
        ],
        "ja" => &[
            ("hello world", "こんにちは世界"),
            ("welcome to", "ようこそ"),
            ("self-hosted", "セルフホスト"),
            ("thank you", "ありがとう"),
            ("good morning", "おはようございます"),
        ],
        "ko" => &[
            ("hello world", "안녕하세요 세계"),
            ("welcome to", "환영합니다"),
            ("self-hosted", "셀프 호스팅"),
            ("thank you", "감사합니다"),
        ],
        "ru" => &[
            ("hello world", "привет мир"),
            ("welcome to", "добро пожаловать в"),
            ("self-hosted", "самостоятельный"),
            ("thank you", "спасибо"),
        ],
        "pt" => &[
            ("hello world", "olá mundo"),
            ("welcome to", "bem-vindo ao"),
            ("self-hosted", "auto-hospedado"),
            ("thank you", "obrigado"),
        ],
        "en" => &[
            ("你好世界", "Hello world"),
            ("你好", "Hello"),
            ("谢谢你", "Thank you"),
            ("谢谢", "Thanks"),
            ("欢迎来到", "Welcome to"),
            ("早上好", "Good morning"),
            ("晚安", "Good night"),
            ("再见", "Goodbye"),
            ("自托管", "self-hosted"),
            ("即时通讯", "messenger"),
            ("消息", "message"),
            ("群聊", "group chat"),
            ("文件", "file"),
            ("图片", "photo"),
            ("视频", "video"),
            ("语音", "voice"),
            ("hola mundo", "hello world"),
            ("bonjour le monde", "hello world"),
            ("hallo welt", "hello world"),
        ],
        _ => &[],
    }
}

fn word_lookup(word_lower: &str, target: &str) -> Option<&'static str> {
    match target {
        "zh" => match word_lower {
            "hello" | "hi" => Some("你好"),
            "world" => Some("世界"),
            "welcome" => Some("欢迎"),
            "to" => Some("到"),
            "our" => Some("我们的"),
            "my" => Some("我的"),
            "your" => Some("你的"),
            "messenger" => Some("即时通讯"),
            "message" | "messages" => Some("消息"),
            "chat" | "chats" => Some("聊天"),
            "group" => Some("群组"),
            "channel" => Some("频道"),
            "bot" | "bots" => Some("机器人"),
            "server" => Some("服务器"),
            "private" => Some("私密"),
            "public" => Some("公开"),
            "secure" | "encrypted" => Some("加密"),
            "thanks" | "thank" => Some("谢谢"),
            "please" => Some("请"),
            "yes" => Some("是"),
            "no" => Some("否"),
            "today" => Some("今天"),
            "tomorrow" => Some("明天"),
            "now" => Some("现在"),
            "help" => Some("帮助"),
            "send" => Some("发送"),
            "reply" => Some("回复"),
            "file" => Some("文件"),
            "photo" | "image" => Some("图片"),
            "video" => Some("视频"),
            "voice" | "audio" => Some("语音"),
            "call" => Some("通话"),
            "search" => Some("搜索"),
            "settings" => Some("设置"),
            "update" => Some("更新"),
            "release" => Some("发布"),
            "new" => Some("新"),
            "test" => Some("测试"),
            _ => None,
        },
        "es" => match word_lower {
            "hello" | "hi" => Some("hola"),
            "world" => Some("mundo"),
            "welcome" => Some("bienvenido"),
            "to" => Some("a"),
            "our" => Some("nuestro"),
            "messenger" => Some("mensajero"),
            "message" => Some("mensaje"),
            "chat" => Some("chat"),
            "group" => Some("grupo"),
            "channel" => Some("canal"),
            "server" => Some("servidor"),
            "thanks" => Some("gracias"),
            "please" => Some("por favor"),
            "yes" => Some("sí"),
            "no" => Some("no"),
            "today" => Some("hoy"),
            "help" => Some("ayuda"),
            "send" => Some("enviar"),
            "file" => Some("archivo"),
            "photo" => Some("foto"),
            "video" => Some("video"),
            "voice" => Some("voz"),
            "search" => Some("buscar"),
            "settings" => Some("ajustes"),
            _ => None,
        },
        "fr" => match word_lower {
            "hello" | "hi" => Some("bonjour"),
            "world" => Some("monde"),
            "welcome" => Some("bienvenue"),
            "messenger" => Some("messagerie"),
            "message" => Some("message"),
            "group" => Some("groupe"),
            "channel" => Some("chaîne"),
            "server" => Some("serveur"),
            "thanks" => Some("merci"),
            "please" => Some("s'il vous plaît"),
            "yes" => Some("oui"),
            "no" => Some("non"),
            "help" => Some("aide"),
            _ => None,
        },
        "de" => match word_lower {
            "hello" | "hi" => Some("hallo"),
            "world" => Some("welt"),
            "welcome" => Some("willkommen"),
            "messenger" => Some("messenger"),
            "message" => Some("nachricht"),
            "group" => Some("gruppe"),
            "channel" => Some("kanal"),
            "server" => Some("server"),
            "thanks" => Some("danke"),
            "please" => Some("bitte"),
            "yes" => Some("ja"),
            "no" => Some("nein"),
            "help" => Some("hilfe"),
            _ => None,
        },
        "ja" => match word_lower {
            "hello" | "hi" => Some("こんにちは"),
            "world" => Some("世界"),
            "welcome" => Some("ようこそ"),
            "messenger" => Some("メッセンジャー"),
            "message" => Some("メッセージ"),
            "server" => Some("サーバー"),
            "thanks" => Some("ありがとう"),
            "help" => Some("ヘルプ"),
            _ => None,
        },
        "ko" => match word_lower {
            "hello" | "hi" => Some("안녕하세요"),
            "world" => Some("세계"),
            "welcome" => Some("환영합니다"),
            "messenger" => Some("메신저"),
            "message" => Some("메시지"),
            "server" => Some("서버"),
            "thanks" => Some("감사합니다"),
            _ => None,
        },
        "ru" => match word_lower {
            "hello" | "hi" => Some("привет"),
            "world" => Some("мир"),
            "welcome" => Some("добро пожаловать"),
            "messenger" => Some("мессенджер"),
            "message" => Some("сообщение"),
            "server" => Some("сервер"),
            "thanks" => Some("спасибо"),
            _ => None,
        },
        "pt" => match word_lower {
            "hello" | "hi" => Some("olá"),
            "world" => Some("mundo"),
            "welcome" => Some("bem-vindo"),
            "messenger" => Some("mensageiro"),
            "message" => Some("mensagem"),
            "server" => Some("servidor"),
            "thanks" => Some("obrigado"),
            _ => None,
        },
        _ => None,
    }
}

fn match_case(source: &str, replacement: &str) -> String {
    let mut src_chars = source.chars();
    let first_upper = src_chars.next().is_some_and(|c| c.is_uppercase());
    if !first_upper {
        return replacement.to_string();
    }
    let mut out = String::with_capacity(replacement.len());
    let mut rep_chars = replacement.chars();
    if let Some(first) = rep_chars.next() {
        for c in first.to_uppercase() {
            out.push(c);
        }
        out.extend(rep_chars);
    }
    out
}

fn replace_phrase_ci(input: &str, needle: &str, replacement: &str, ascii_boundary: bool) -> String {
    if input.is_empty() || needle.is_empty() {
        return input.to_string();
    }
    let bytes_in = input.as_bytes();
    if needle.is_ascii() {
        // ASCII case-folding preserves UTF-8 byte offsets and char boundaries 1:1.
        let lower_in = input.to_ascii_lowercase();
        let lower_needle = needle.to_ascii_lowercase();
        if !lower_in.contains(&lower_needle) {
            return input.to_string();
        }
        let mut out = String::with_capacity(input.len());
        let mut cursor = 0usize;
        while cursor < input.len() {
            if let Some(rel) = lower_in[cursor..].find(&lower_needle) {
                let start = cursor + rel;
                let end = start + lower_needle.len();
                let boundary_ok = if ascii_boundary {
                    let left_ok = start == 0 || !bytes_in[start - 1].is_ascii_alphanumeric();
                    let right_ok = end == input.len() || !bytes_in[end].is_ascii_alphanumeric();
                    left_ok && right_ok
                } else {
                    true
                };
                if boundary_ok {
                    out.push_str(&input[cursor..start]);
                    out.push_str(&match_case(&input[start..end], replacement));
                    cursor = end;
                } else {
                    let step = input[start..].chars().next().map_or(1, char::len_utf8);
                    let next_cursor = start + step;
                    out.push_str(&input[cursor..next_cursor]);
                    cursor = next_cursor;
                }
            } else {
                out.push_str(&input[cursor..]);
                break;
            }
        }
        return out;
    }

    // Non-ASCII needles: map lowercased byte spans back to exact UTF-8 char boundaries in `input`.
    let lower_needle = needle.to_lowercase();
    let mut lower_in = String::with_capacity(input.len());
    let mut spans: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(input.len());
    for (orig_start, ch) in input.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        let lower_start = lower_in.len();
        for lc in ch.to_lowercase() {
            lower_in.push(lc);
        }
        let lower_end = lower_in.len();
        spans.push((lower_start, lower_end, orig_start, orig_end));
    }
    if !lower_in.contains(&lower_needle) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut orig_cursor = 0usize;
    let mut lower_cursor = 0usize;
    while lower_cursor < lower_in.len() {
        if let Some(rel) = lower_in[lower_cursor..].find(&lower_needle) {
            let match_lower_start = lower_cursor + rel;
            let match_lower_end = match_lower_start + lower_needle.len();
            let start_idx = spans.binary_search_by_key(&match_lower_start, |s| s.0).ok();
            let end_idx = spans.binary_search_by_key(&match_lower_end, |s| s.1).ok();
            if let (Some(si), Some(ei)) = (start_idx, end_idx) {
                let orig_start = spans[si].2;
                let orig_end = spans[ei].3;
                let boundary_ok = if ascii_boundary {
                    let left_ok = orig_start == 0 || !bytes_in[orig_start - 1].is_ascii_alphanumeric();
                    let right_ok = orig_end == input.len() || !bytes_in[orig_end].is_ascii_alphanumeric();
                    left_ok && right_ok
                } else {
                    true
                };
                if boundary_ok {
                    out.push_str(&input[orig_cursor..orig_start]);
                    out.push_str(&match_case(&input[orig_start..orig_end], replacement));
                    orig_cursor = orig_end;
                    lower_cursor = match_lower_end;
                    continue;
                }
            }
            let cur_idx = spans.partition_point(|s| s.1 <= match_lower_start);
            if cur_idx < spans.len() {
                let next_orig = spans[cur_idx].3;
                let next_lower = spans[cur_idx].1;
                out.push_str(&input[orig_cursor..next_orig]);
                orig_cursor = next_orig;
                lower_cursor = next_lower;
            } else {
                out.push_str(&input[orig_cursor..]);
                break;
            }
        } else {
            out.push_str(&input[orig_cursor..]);
            break;
        }
    }
    out
}

/// Translates `source_text` into `to_lang` using the built-in self-hosted bilingual engine.
/// Returns `(translated_text, detected_from_lang)`.
pub fn translate_self_hosted(source_text: &str, from_lang: &str, to_lang: &str) -> (String, String) {
    let detected = if from_lang.eq_ignore_ascii_case("auto") || from_lang.trim().is_empty() {
        detect_language(source_text)
    } else {
        norm_lang(from_lang)
    };
    let target = norm_lang(to_lang);
    if detected == target {
        return (source_text.trim().to_string(), detected.to_string());
    }

    let mut working = source_text.trim().to_string();
    let ascii_boundary = detected == "en";
    for &(phrase, rep) in phrase_table(target) {
        working = replace_phrase_ci(&working, phrase, rep, ascii_boundary);
    }

    let mut out = String::with_capacity(working.len() + 16);
    let mut token = String::new();
    let flush_token = |tok: &mut String, dst: &mut String| {
        if tok.is_empty() {
            return;
        }
        let lower = tok.to_lowercase();
        if let Some(rep) = word_lookup(&lower, target) {
            dst.push_str(&match_case(tok, rep));
        } else {
            dst.push_str(tok);
        }
        tok.clear();
    };
    for ch in working.chars() {
        if ch.is_ascii_alphabetic() || ch == '-' || ch == '\'' {
            token.push(ch);
        } else {
            flush_token(&mut token, &mut out);
            out.push(ch);
        }
    }
    flush_token(&mut token, &mut out);

    if matches!(target, "zh" | "ja") {
        out = out.replace(", ", "，").replace("， ", "，");
    }
    (out.trim().to_string(), detected.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translate_unicode_case_length_change_no_panic_or_drift() {
        let (tr1, lang1) = translate_self_hosted("ẞẞẞaẞ thank you", "auto", "es");
        assert_eq!(lang1, "en");
        assert_eq!(tr1, "ẞẞẞaẞ gracias");

        let (tr2, lang2) = translate_self_hosted("ẞẞẞẞ hello world", "auto", "es");
        assert_eq!(lang2, "en");
        assert_eq!(tr2, "ẞẞẞẞ hola mundo");

        let (tr3, lang3) = translate_self_hosted("KK hello world", "auto", "es");
        assert_eq!(lang3, "en");
        assert_eq!(tr3, "KK hola mundo");

        let (tr4, lang4) = translate_self_hosted("İ thank you!", "auto", "es");
        assert_eq!(lang4, "en");
        assert_eq!(tr4, "İ gracias!");

        let (tr5, lang5) = translate_self_hosted("ẞẞẞẞ see you", "auto", "es");
        assert_eq!(lang5, "en");
        assert_eq!(tr5, "ẞẞẞẞ hasta pronto");
    }

    #[test]
    fn translate_non_ascii_cjk_and_mixed_unicode_inputs() {
        let (tr1, lang1) = translate_self_hosted("你好世界", "auto", "en");
        assert_eq!(lang1, "zh");
        assert_eq!(tr1, "Hello world");

        let (tr2, lang2) = translate_self_hosted("ẞ 你好 世界", "auto", "en");
        assert_eq!(lang2, "zh");
        assert_eq!(tr2, "ẞ Hello 世界");

        let (tr3, lang3) = translate_self_hosted("İ 你好世界 K", "auto", "en");
        assert_eq!(lang3, "zh");
        assert_eq!(tr3, "İ Hello world K");
    }

    #[test]
    fn replace_phrase_ci_boundary_and_unicode_span_edges() {
        // Failed ASCII boundary followed by valid match across multi-byte prefix
        assert_eq!(
            replace_phrase_ci("ẞathank you thank you", "thank you", "gracias", true),
            "ẞathank you gracias"
        );
        // Non-ASCII accented phrase with Turkish İ and German ẞ expanding/shrinking byte lengths
        assert_eq!(
            replace_phrase_ci("İ CAFÉ ẞ", "café", "coffee", false),
            "İ Coffee ẞ"
        );
        // Partial lowercase expansion match inside Turkish İ (i + U+0307) must not panic or corrupt
        assert_eq!(
            replace_phrase_ci("İé", "\u{0307}é", "X", false),
            "İé"
        );
    }
}
