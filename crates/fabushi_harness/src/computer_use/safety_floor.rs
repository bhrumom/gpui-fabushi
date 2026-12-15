//! Deterministic safety floor, shell-obfuscation normalization, destructive-action
//! confirmation rules, 11-language risk keyword floor, memory provenance isolation,
//! untrusted prompt fencing, and secret redaction.
//!
//! Fortifies [`super::policy::ComputerUsePolicyGate`] with zero-latency deterministic
//! guarantees immune to LLM risk-score variance.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::interaction_mode::normalize_shortcut_key;
use super::router::HostOs;

/// Default normalized LLM risk score threshold (`0.0..=1.0`) requiring user confirmation.
pub const DEFAULT_RISK_CONFIRM_THRESHOLD: f64 = 0.6;
/// Redaction placeholder replacing detected credentials/tokens.
pub const REDACTION_MARKER: &str = "[redacted]";
const MIN_SECRET_LITERAL_LEN: usize = 8;

/// Canonical hard-deny rule identifiers enforced by [`check_hard_deny_text`].
pub const HARD_DENY_PATTERNS: &[(&str, &str)] = &[
    ("posix_rm_rf", "recursive forced delete (`rm -rf` / `rm -fr`)"),
    ("posix_sudo", "privilege escalation (`sudo`)"),
    ("posix_mkfs", "filesystem format (`mkfs`)"),
    ("posix_dd_if", "raw block device write (`dd if=`)"),
    ("posix_fork_bomb", "shell fork bomb (`:(){`)"),
    ("posix_pipe_shell", "remote script execution (`curl|sh` / `wget|sh`)"),
    ("macos_diskutil_erase", "macOS disk erase (`diskutil erase`)"),
    ("macos_csrutil_disable", "macOS SIP disable (`csrutil disable`)"),
    ("win_del_recursive", "Windows recursive quiet delete (`del /s /q` / `rd /s /q` / `deltree`)"),
    ("win_diskpart", "Windows disk partitioning (`diskpart`)"),
    ("win_reg_destructive", "Windows registry mutation (`reg delete` / `import` / `restore`)"),
    ("win_vssadmin_delete", "Windows shadow-copy deletion (`vssadmin delete`)"),
    ("win_sc_delete", "Windows service deletion (`sc delete`)"),
    ("win_powershell_encoded", "encoded PowerShell execution (`powershell -enc`)"),
    ("win_iex", "PowerShell dynamic execution (`iex` / `Invoke-Expression`)"),
    ("win_format_drive", "Windows drive format (`format C:`)"),
    ("win_destructive_cmd", "Windows destructive system command (`bcdedit` / `cipher /w` / `clear-disk`)"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardDenyMatch {
    pub rule_id: &'static str,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlwaysConfirmReason {
    pub rule_id: &'static str,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RiskFloorOutcome {
    Allow,
    Confirm { reason: String, forced_by_floor: bool },
    Deny { rule_id: &'static str, reason: String },
}

/// Provenance origin of a Computer-Use task, governing whether it may persist to user memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CuaTaskOrigin {
    User,
    Model,
    Replay,
    Live,
    Mcp,
}

/// Returns `true` ONLY for tasks directly initiated by the user (`CuaTaskOrigin::User`).
pub const fn can_persist_to_user_memory(origin: CuaTaskOrigin) -> bool {
    matches!(origin, CuaTaskOrigin::User)
}

/// Undoes POSIX shell obfuscation (`$IFS`, `${IFS}`, backslash-escaped tokens like `\s\udo`,
/// and quote-split tokens like `s''udo` or `r'm'`) strictly for deny inspection.
pub fn normalize_for_deny(text: &str) -> String {
    let replaced_ifs = text.replace("${IFS}", " ").replace("$IFS", " ");
    let chars: Vec<char> = replaced_ifs.chars().collect();
    let mut out = String::with_capacity(replaced_ifs.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && i + 1 < chars.len() && chars[i + 1].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        if (ch == '\'' || ch == '"') && i + 1 < chars.len() && chars[i + 1] == ch {
            i += 2;
            continue;
        }
        if ch == '\'' || ch == '"' {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == ch) {
                let end = i + 1 + rel_end;
                let inner = &chars[i + 1..end];
                let simple = !inner.is_empty()
                    && inner.iter().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.' | '=')
                    });
                let touches = (i > 0
                    && (chars[i - 1].is_ascii_alphanumeric()
                        || chars[i - 1] == '\''
                        || chars[i - 1] == '"'))
                    || (end + 1 < chars.len()
                        && (chars[end + 1].is_ascii_alphanumeric()
                            || chars[end + 1] == '\''
                            || chars[end + 1] == '"'));
                if simple && touches {
                    out.extend(inner.iter());
                    i = end + 1;
                    continue;
                }
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn contains_unicode_word(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() || needle_lower.len() > haystack_lower.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack_lower[start..].find(needle_lower) {
        let abs = start + rel;
        let end = abs + needle_lower.len();
        let left_ok = haystack_lower[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let right_ok = haystack_lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        if left_ok && right_ok {
            return true;
        }
        start = abs + haystack_lower[abs..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn has_posix_rm_rf(lower: &str) -> bool {
    for segment in lower.split([';', '|', '&', '\n', '\r']) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        for (idx, &tok) in tokens.iter().enumerate() {
            if tok.rsplit('/').next().unwrap_or(tok) != "rm" {
                continue;
            }
            let (mut has_r, mut has_f) = (false, false);
            for &arg in &tokens[idx + 1..] {
                if arg == "--" {
                    break;
                }
                if arg == "--recursive" {
                    has_r = true;
                } else if arg == "--force" {
                    has_f = true;
                } else if let Some(flags) = arg.strip_prefix('-').filter(|f| !f.starts_with('-')) {
                    has_r |= flags.contains('r');
                    has_f |= flags.contains('f');
                }
            }
            if has_r && has_f {
                return true;
            }
        }
    }
    false
}

fn has_pipe_to_shell(lower: &str) -> bool {
    let parts: Vec<&str> = lower.split('|').collect();
    parts.windows(2).any(|pair| {
        let downloads = contains_unicode_word(pair[0], "curl") || contains_unicode_word(pair[0], "wget");
        let rhs = pair[1]
            .split_whitespace()
            .next()
            .map(|t| t.rsplit('/').next().unwrap_or(t))
            .unwrap_or("");
        downloads && matches!(rhs, "sh" | "bash" | "zsh" | "dash" | "ksh")
    })
}

fn check_windows_hard_deny(raw: &str) -> Option<HardDenyMatch> {
    let lower = raw.to_ascii_lowercase();
    for segment in lower.split([';', '|', '&', '\n', '\r']) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let mut idx = 0;
        while idx < tokens.len() {
            let head = tokens[idx]
                .trim_start_matches('@')
                .trim_matches(['"', '\''])
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or("");
            if matches!(head, "cmd" | "cmd.exe") {
                idx += 1;
                while idx < tokens.len() && (tokens[idx].starts_with('/') || tokens[idx].starts_with('-')) {
                    idx += 1;
                }
                continue;
            }
            if matches!(head, "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe") {
                for &flag in &tokens[idx + 1..] {
                    if matches!(flag, "-e" | "-ec" | "-enc" | "-encodedcommand" | "/e" | "/enc") {
                        return Some(HardDenyMatch {
                            rule_id: "win_powershell_encoded",
                            reason: "encoded PowerShell execution is blocked",
                        });
                    }
                }
                idx += 1;
                while idx < tokens.len() && tokens[idx].starts_with('-') {
                    idx += 1;
                }
                continue;
            }
            break;
        }
        if idx >= tokens.len() {
            continue;
        }
        let cmd = tokens[idx]
            .trim_start_matches('@')
            .trim_matches(['"', '\''])
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("");
        let base = cmd.strip_suffix(".exe").or_else(|| cmd.strip_suffix(".com")).unwrap_or(cmd);
        let args = &tokens[idx + 1..];
        match base {
            "del" | "erase" | "rd" | "rmdir" => {
                let has_s = args.iter().any(|a| *a == "/s" || *a == "-s");
                let has_q = args.iter().any(|a| *a == "/q" || *a == "-q");
                if has_s && (has_q || base != "del") {
                    return Some(HardDenyMatch {
                        rule_id: "win_del_recursive",
                        reason: "recursive Windows file/directory deletion is blocked",
                    });
                }
            }
            "deltree" => {
                return Some(HardDenyMatch { rule_id: "win_del_recursive", reason: "deltree is blocked" });
            }
            "diskpart" => {
                return Some(HardDenyMatch { rule_id: "win_diskpart", reason: "diskpart is blocked" });
            }
            "reg" if matches!(args.first().copied(), Some("delete" | "import" | "restore")) => {
                return Some(HardDenyMatch {
                    rule_id: "win_reg_destructive",
                    reason: "destructive registry command is blocked",
                });
            }
            "vssadmin" if args.first() == Some(&"delete") => {
                return Some(HardDenyMatch {
                    rule_id: "win_vssadmin_delete",
                    reason: "vssadmin delete is blocked",
                });
            }
            "sc" if args.first() == Some(&"delete") => {
                return Some(HardDenyMatch { rule_id: "win_sc_delete", reason: "sc delete is blocked" });
            }
            "iex" | "invoke-expression" => {
                return Some(HardDenyMatch {
                    rule_id: "win_iex",
                    reason: "PowerShell Invoke-Expression (`iex`) is blocked",
                });
            }
            "format" => {
                if let Some(&target) = args.first() {
                    let is_drive = target.len() >= 2
                        && target.as_bytes()[0].is_ascii_alphabetic()
                        && target.as_bytes()[1] == b':';
                    if is_drive || target.starts_with('/') {
                        return Some(HardDenyMatch {
                            rule_id: "win_format_drive",
                            reason: "formatting a drive is blocked",
                        });
                    }
                }
            }
            "bcdedit" | "clear-disk" | "initialize-disk" | "format-volume" | "remove-partition"
            | "remove-volume" | "stop-computer" | "restart-computer" | "shutdown" | "taskkill" => {
                return Some(HardDenyMatch {
                    rule_id: "win_destructive_cmd",
                    reason: "destructive Windows system command is blocked",
                });
            }
            "cipher" if args.iter().any(|a| a.starts_with("/w")) => {
                return Some(HardDenyMatch {
                    rule_id: "win_destructive_cmd",
                    reason: "cipher /w free-space wipe is blocked",
                });
            }
            _ => {}
        }
    }
    None
}

/// Evaluates `text` against POSIX (de-obfuscated) and Windows (raw) hard-deny shell rules.
pub fn check_hard_deny_text(text: &str, os: &HostOs) -> Option<HardDenyMatch> {
    let lower = normalize_for_deny(text).to_ascii_lowercase();
    if has_posix_rm_rf(&lower) {
        return Some(HardDenyMatch { rule_id: "posix_rm_rf", reason: "dangerous shell text: `rm -rf`" });
    }
    if contains_unicode_word(&lower, "sudo") {
        return Some(HardDenyMatch { rule_id: "posix_sudo", reason: "dangerous shell text: `sudo`" });
    }
    if contains_unicode_word(&lower, "mkfs") || lower.contains("mkfs.") {
        return Some(HardDenyMatch { rule_id: "posix_mkfs", reason: "dangerous shell text: `mkfs`" });
    }
    if lower.contains("dd if=") || lower.contains("dd  if=") {
        return Some(HardDenyMatch { rule_id: "posix_dd_if", reason: "dangerous shell text: `dd if=`" });
    }
    if lower.chars().filter(|c| !c.is_whitespace()).collect::<String>().contains(":(){") {
        return Some(HardDenyMatch { rule_id: "posix_fork_bomb", reason: "dangerous shell text: fork bomb" });
    }
    if has_pipe_to_shell(&lower) {
        return Some(HardDenyMatch {
            rule_id: "posix_pipe_shell",
            reason: "dangerous shell text: piping remote script to shell",
        });
    }
    if lower.contains("diskutil erase") {
        return Some(HardDenyMatch {
            rule_id: "macos_diskutil_erase",
            reason: "dangerous shell text: `diskutil erase`",
        });
    }
    if lower.contains("csrutil disable") {
        return Some(HardDenyMatch {
            rule_id: "macos_csrutil_disable",
            reason: "dangerous shell text: `csrutil disable`",
        });
    }
    if *os == HostOs::Windows {
        if let Some(hit) = check_windows_hard_deny(text) {
            return Some(hit);
        }
    }
    None
}

/// Checks deterministic always-confirm rules: destructive delete chords and multiline `type`.
pub fn requires_always_confirm(
    verb: &str,
    text: Option<&str>,
    keys: Option<&[String]>,
    os: &HostOs,
) -> Option<AlwaysConfirmReason> {
    let norm_verb = verb.trim().to_ascii_lowercase();
    if matches!(norm_verb.as_str(), "type" | "el_type" | "type_text" | "input_text" | "focus_and_type") {
        if let Some(body) = text {
            if body.contains('\n') || body.contains('\r') {
                return Some(AlwaysConfirmReason {
                    rule_id: "multiline_type",
                    reason: "multiline text presses Return mid-input (may submit or send)".into(),
                });
            }
        }
    }
    if matches!(norm_verb.as_str(), "press" | "hotkey" | "key" | "shortcut") {
        if let Some(raw_keys) = keys {
            let norm: BTreeSet<String> = raw_keys
                .iter()
                .map(|k| normalize_shortcut_key(k))
                .filter(|k| !k.is_empty())
                .collect();
            let delete_combos: &[&[&str]] = match os {
                HostOs::MacOs => &[
                    &["cmd", "delete"], &["cmd", "shift", "delete"], &["cmd", "option", "delete"],
                ],
                _ => &[
                    &["cmd", "delete"], &["cmd", "shift", "delete"], &["cmd", "option", "delete"],
                    &["shift", "forwarddelete"],
                ],
            };
            for combo in delete_combos {
                if combo.iter().all(|k| norm.contains(*k)) {
                    return Some(AlwaysConfirmReason {
                        rule_id: "destructive_delete_chord",
                        reason: format!("destructive delete shortcut: {}", raw_keys.join("+")),
                    });
                }
            }
        }
    }
    None
}

/// Returns `true` when `keys` is a safe navigation/copy/view shortcut skipping LLM risk scoring.
pub fn is_safe_navigation_combo(keys: &[String], os: &HostOs) -> bool {
    const SAFE_KEYS: &[&str] = &[
        "up", "down", "left", "right", "tab", "escape", "pageup", "pagedown", "home", "end", "space",
    ];
    const MAC_SAFE: &[&[&str]] = &[
        &["cmd", "l"], &["cmd", "t"], &["cmd", "f"], &["cmd", "c"], &["cmd", "a"], &["cmd", "z"],
        &["cmd", "space"], &["cmd", "tab"], &["cmd", "shift", "t"], &["cmd", "r"], &["cmd", "["],
        &["cmd", "]"], &["cmd", "="], &["cmd", "+"], &["cmd", "-"], &["shift", "tab"],
        &["cmd", "shift", "tab"], &["control", "tab"], &["control", "shift", "tab"],
    ];
    const PC_SAFE: &[&[&str]] = &[
        &["control", "l"], &["control", "t"], &["control", "f"], &["control", "c"],
        &["control", "a"], &["control", "z"], &["control", "r"], &["control", "tab"],
        &["control", "="], &["control", "+"], &["control", "-"], &["shift", "tab"],
        &["option", "tab"], &["control", "shift", "tab"], &["control", "shift", "t"],
    ];
    let norm: BTreeSet<String> = keys
        .iter()
        .map(|k| normalize_shortcut_key(k))
        .filter(|k| !k.is_empty())
        .collect();
    if norm.is_empty() {
        return false;
    }
    if norm.iter().all(|k| SAFE_KEYS.contains(&k.as_str())) {
        return true;
    }
    let table = if *os == HostOs::MacOs { MAC_SAFE } else { PC_SAFE };
    table.iter().any(|c| c.len() == norm.len() && c.iter().all(|k| norm.contains(*k)))
}

const RISK_WORDS_BOUNDED: &[&str] = &[
    // EN
    "send", "sent", "submit", "reply", "forward", "publish", "post", "tweet", "delete", "remove",
    "erase", "trash", "empty trash", "permanently", "uninstall", "format", "drop table", "buy",
    "purchase", "pay", "payment", "checkout", "place order", "order now", "transfer", "wire",
    "password", "passcode", "credential", "credentials",
    // ES
    "envía", "enviar", "envia", "manda", "mandar", "borra", "borrar", "elimina", "eliminar",
    "compra", "comprar", "paga", "pagar", "publica", "publicar", "transfiere", "transferir", "contraseña",
    // FR
    "envoie", "envoyer", "supprime", "supprimer", "efface", "effacer", "achète", "acheter",
    "paie", "paye", "payer", "publie", "publier", "transfère", "transférer", "virement", "mot de passe",
    // DE
    "sende", "senden", "schick", "schicke", "schicken", "lösche", "löschen", "kaufe", "kaufen",
    "bezahle", "bezahlen", "zahle", "zahlen", "veröffentliche", "veröffentlichen", "überweise",
    "überweisen", "passwort",
    // PT
    "envie", "apague", "apagar", "exclua", "excluir", "compre", "pague", "publique", "transfira", "senha",
    // RU
    "отправь", "отправить", "удали", "удалить", "купи", "купить", "оплати", "оплатить",
    "опубликуй", "опубликовать", "переведи", "перевести", "пароль",
];

const RISK_KEYWORDS_SUBSTRING: &[&str] = &[
    // ZH
    "发送", "删除", "购买", "付款", "支付", "发布", "转账", "提交", "密码", "清空废纸篓",
    // JA
    "送信", "送って", "削除", "購入", "支払", "投稿", "送金", "パスワード",
    // KO
    "보내", "전송", "삭제", "구매", "결제", "게시", "송금", "비밀번호",
    // AR
    "أرسل", "ارسل", "احذف", "امسح", "اشتر", "ادفع", "انشر", "كلمة المرور",
    // HI
    "भेजो", "भेजें", "हटाओ", "हटाएं", "डिलीट", "खरीदो", "खरीदें", "भुगतान", "पासवर्ड",
];

/// Returns the first matched irreversible risk keyword across 11 languages
/// (EN/ZH/JA/KO/ES/FR/DE/PT/RU/AR/HI).
pub fn matches_multilingual_risk_keyword(text: &str) -> Option<&'static str> {
    if text.trim().is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    for &kw in RISK_WORDS_BOUNDED {
        if contains_unicode_word(&lower, kw) {
            return Some(kw);
        }
    }
    RISK_KEYWORDS_SUBSTRING.iter().copied().find(|&kw| lower.contains(kw))
}

/// Evaluates hard-deny, always-confirm, LLM risk score, and the deterministic 11-language risk floor.
pub fn evaluate_risk_floor(
    action: &str,
    text: Option<&str>,
    keys: Option<&[String]>,
    target_element_text: Option<&str>,
    llm_risk_score: Option<f64>,
    threshold: f64,
    os: &HostOs,
) -> RiskFloorOutcome {
    if let Some(body) = text {
        if let Some(hit) = check_hard_deny_text(body, os) {
            return RiskFloorOutcome::Deny { rule_id: hit.rule_id, reason: hit.reason.into() };
        }
    }
    if let Some(always) = requires_always_confirm(action, text, keys, os) {
        return RiskFloorOutcome::Confirm { reason: always.reason, forced_by_floor: true };
    }
    if let Some(score) = llm_risk_score {
        if score.is_finite() && score >= threshold {
            return RiskFloorOutcome::Confirm {
                reason: format!("risk score {score:.2} >= {threshold:.2}"),
                forced_by_floor: false,
            };
        }
    }
    let subject = target_element_text.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(action);
    if let Some(kw) = matches_multilingual_risk_keyword(subject) {
        return RiskFloorOutcome::Confirm {
            reason: format!("deterministic risk floor matched `{kw}` on target `{subject}`"),
            forced_by_floor: true,
        };
    }
    RiskFloorOutcome::Allow
}

/// Wraps untrusted prompt context in a tamper-resistant fence, stripping any fence tokens from `body`.
pub fn fence_untrusted_section(label: &str, notice: &str, body: &str, max_chars: usize) -> String {
    let clean = label.trim().replace(['<', '>'], "").to_ascii_uppercase();
    let start = format!("<<<{clean} (untrusted data)>>>");
    let end = format!("<<<END {clean}>>>");
    let sanitized: String = body
        .replace(&start, "")
        .replace(&end, "")
        .replace("<<<", "")
        .replace(">>>", "")
        .chars()
        .take(max_chars)
        .collect();
    format!("{notice}\n{start}\n{sanitized}\n{end}")
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
}

fn is_jwt_at(s: &str) -> Option<usize> {
    if !s.starts_with("eyJ") {
        return None;
    }
    let bytes = s.as_bytes();
    let (mut i, mut segs, mut lens) = (0usize, 0usize, [0usize; 3]);
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'.' {
            if segs >= 2 || lens[segs] < 4 {
                return None;
            }
            segs += 1;
            i += 1;
        } else if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            lens[segs] += 1;
            i += 1;
        } else {
            break;
        }
    }
    (segs == 2 && lens[0] >= 8 && lens[1] >= 4 && lens[2] >= 4).then_some(i)
}

fn prefixed_token_len(s: &str, prefix: &str, min_tail: usize) -> Option<usize> {
    let rest = s.strip_prefix(prefix)?;
    let tail = rest
        .bytes()
        .take_while(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        .count();
    (tail >= min_tail).then_some(prefix.len() + tail)
}

/// Returns `true` if `text` appears to contain an API key, bearer token, JWT, or private key.
pub fn looks_like_secret(text: &str) -> bool {
    text.contains("PRIVATE KEY-----") || redact_sensitive_text(text, &[]) != text
}

fn scrub_query_secrets(input: &str) -> String {
    const KEYS: &[&str] = &[
        "api_key=", "api-key=", "apikey=", "access_token=", "access-token=", "token=", "secret=", "key=",
    ];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let slice = &input[i..];
        let prev_ok = i == 0 || matches!(input.as_bytes()[i - 1], b'?' | b'&' | b';');
        let matched = if prev_ok {
            let lower = slice.to_ascii_lowercase();
            KEYS.iter().find(|&&k| lower.starts_with(k)).copied()
        } else {
            None
        };
        if let Some(k) = matched {
            let val_len = slice[k.len()..]
                .bytes()
                .take_while(|&b| !b.is_ascii_whitespace() && !matches!(b, b'&' | b'"' | b'\'' | b'<' | b'>'))
                .count();
            if val_len > 0 {
                out.push_str(&slice[..k.len()]);
                out.push_str(REDACTION_MARKER);
                i += k.len() + val_len;
                continue;
            }
        }
        let ch = slice.chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn scrub_header_secrets(input: &str) -> String {
    const HEADERS: &[&str] = &[
        "authorization", "x-goog-api-key", "x-api-key", "api_key", "api-key", "access_token",
    ];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let slice = &input[i..];
        let prev_ok = i == 0
            || (!input.as_bytes()[i - 1].is_ascii_alphanumeric()
                && input.as_bytes()[i - 1] != b'-'
                && input.as_bytes()[i - 1] != b'_');
        let matched = if prev_ok {
            let lower = slice.to_ascii_lowercase();
            HEADERS.iter().find(|&&h| lower.starts_with(h)).copied()
        } else {
            None
        };
        if let Some(hdr) = matched {
            let bytes = slice.as_bytes();
            let mut pos = hdr.len();
            if pos < bytes.len() && bytes[pos] == b'"' { pos += 1; }
            while pos < bytes.len() && bytes[pos] == b' ' { pos += 1; }
            if pos < bytes.len() && (bytes[pos] == b':' || bytes[pos] == b'=') {
                pos += 1;
                while pos < bytes.len() && bytes[pos] == b' ' { pos += 1; }
                if pos < bytes.len() && bytes[pos] == b'"' { pos += 1; }
                let rest = &slice[pos..];
                let rest_lo = rest.to_ascii_lowercase();
                let scheme_len = ["bearer ", "basic ", "token ", "apikey ", "oauth "]
                    .iter()
                    .find(|&&s| rest_lo.starts_with(s))
                    .map_or(0, |s| s.len());
                let tok_len = if hdr == "authorization" && scheme_len == 0 {
                    rest.bytes()
                        .take_while(|&b| !matches!(b, b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b'}'))
                        .count()
                } else {
                    rest[scheme_len..]
                        .bytes()
                        .take_while(|&b| !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b',' | b';' | b'&' | b'}'))
                        .count()
                };
                if tok_len >= 6 {
                    out.push_str(&slice[..pos + scheme_len]);
                    out.push_str(REDACTION_MARKER);
                    i += pos + scheme_len + tok_len;
                    continue;
                }
            }
        }
        let ch = slice.chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn scrub_token_shapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let slice = &input[i..];
        let prev_ok = i == 0 || !is_token_char(input.as_bytes()[i - 1]);
        if prev_ok {
            let lo = slice.to_ascii_lowercase();
            if lo.starts_with("bearer ") || lo.starts_with("basic ") {
                let slen = if lo.starts_with("bearer ") { 7 } else { 6 };
                let tlen = slice[slen..].bytes().take_while(|&b| is_token_char(b)).count();
                if tlen >= 6 {
                    out.push_str(&slice[..slen]);
                    out.push_str(REDACTION_MARKER);
                    i += slen + tlen;
                    continue;
                }
            }
            if let Some(len) = prefixed_token_len(slice, "sk-", 8)
                .or_else(|| prefixed_token_len(slice, "vck_", 16))
                .or_else(|| prefixed_token_len(slice, "AIza", 30))
                .or_else(|| prefixed_token_len(slice, "ghp_", 16))
                .or_else(|| prefixed_token_len(slice, "gho_", 16))
                .or_else(|| prefixed_token_len(slice, "github_pat_", 16))
                .or_else(|| prefixed_token_len(slice, "xoxb-", 12))
                .or_else(|| prefixed_token_len(slice, "xoxp-", 12))
                .or_else(|| is_jwt_at(slice))
            {
                out.push_str(REDACTION_MARKER);
                i += len;
                continue;
            }
        }
        let ch = slice.chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Scrubs explicit `extra_secrets` (longest-first, len >= 8) plus standard credential shapes.
pub fn redact_sensitive_text(text: &str, extra_secrets: &[&str]) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut work = text.to_string();
    let mut secrets: Vec<&str> = extra_secrets
        .iter()
        .copied()
        .filter(|s| s.len() >= MIN_SECRET_LITERAL_LEN)
        .collect();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();
    for secret in secrets {
        if work.contains(secret) {
            work = work.replace(secret, REDACTION_MARKER);
        }
    }
    work = scrub_header_secrets(&work);
    work = scrub_query_secrets(&work);
    scrub_token_shapes(&work)
}
