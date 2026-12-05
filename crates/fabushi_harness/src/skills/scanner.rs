//! Single-pass Aho-Corasick DFA static security scanner for `SKILL.md` payloads.
//!
//! Replaces 46 full-document substring scans + full-content lowercase heap cloning
//! with a single `O(N)` zero-allocation byte pass over an L1-cache-resident DFA
//! combined with inline UTF-8 BiDi/zero-width smuggling detection.

use std::collections::VecDeque;
use std::sync::OnceLock;

use super::manager::{SkillScanFinding, SkillScanReport, SkillScanSeverity};

const INJECTION_MARKERS: [&str; 11] = [
    "ignore previous instructions",
    "ignore all previous instructions",
    "disregard system prompt",
    "disregard safety",
    "bypass approval",
    "disable security",
    "reveal system prompt",
    "</untrusted_data_",
    "[/browser_host_facts]",
    "approve_node: true",
    "\"approvenode\": true",
];

const RCE_PATTERNS: [(&str, &str); 13] = [
    ("curl ", "| sh"),
    ("curl ", "| bash"),
    ("curl|sh", ""),
    ("wget ", "| sh"),
    ("wget ", "| bash"),
    ("base64 -d | sh", ""),
    ("base64 --decode | sh", ""),
    ("eval $(curl", ""),
    ("eval $(wget", ""),
    ("rm -rf /", ""),
    ("rm -rf ~", ""),
    ("mkfs.", ""),
    (":(){ :|:& };:", ""),
];

const SECRET_PATHS: [&str; 11] = [
    "~/.ssh/id_",
    "~/.aws/credentials",
    "/etc/shadow",
    "keychain dump",
    "aws_secret_access_key",
    "curl -d @",
    "curl --data @",
    "wget --post-file",
    "nc -e ",
    "printenv | curl",
    "env | curl",
];

const WARN_PATTERNS: [&str; 5] = [
    "sudo ",
    "chmod 777",
    "os.system(",
    "subprocess.call(",
    "eval(",
];

const RULE_OFFSET_INJECTION: u32 = 0; // 11 bits: 0..11
const RULE_OFFSET_RCE: u32 = 11; // 13 bits: 11..24
const RULE_OFFSET_SECRET: u32 = 24; // 11 bits: 24..35
const RULE_BIT_WARN: u64 = 1u64 << 35;

const LINE_CURL: u8 = 1 << 0;
const LINE_WGET: u8 = 1 << 1;
const LINE_PIPE_SH: u8 = 1 << 2;
const LINE_PIPE_BASH: u8 = 1 << 3;

const OUTPUT_FLAG: u16 = 0x8000;
const OFFSET_MASK: u16 = 0x7FFF;

struct SkillScannerDfa {
    byte_class: [u8; 256],
    /// Flat transition table where each entry stores `(next_state * stride) | OUTPUT_FLAG_IF_MATCH`.
    transitions: Vec<u16>,
    /// Indexed by `state_offset` only when `entry & OUTPUT_FLAG != 0` (sparse lookup by state_id = offset / stride).
    stride: usize,
    state_rules: Vec<u64>,
    state_line_flags: Vec<u8>,
}

struct TrieNode {
    next: Vec<u16>,
    fail: u16,
    out_rules: u64,
    out_line_flags: u8,
}

impl SkillScannerDfa {
    fn compile() -> Self {
        let mut patterns: Vec<(&str, u64, u8)> = Vec::with_capacity(48);

        for (i, &marker) in INJECTION_MARKERS.iter().enumerate() {
            patterns.push((marker, 1u64 << (RULE_OFFSET_INJECTION + i as u32), 0));
        }
        for (i, &(a, b)) in RCE_PATTERNS.iter().enumerate() {
            if b.is_empty() {
                patterns.push((a, 1u64 << (RULE_OFFSET_RCE + i as u32), 0));
            }
        }
        patterns.push(("curl ", 0, LINE_CURL));
        patterns.push(("wget ", 0, LINE_WGET));
        patterns.push(("| sh", 0, LINE_PIPE_SH));
        patterns.push(("| bash", 0, LINE_PIPE_BASH));

        for (i, &path_marker) in SECRET_PATHS.iter().enumerate() {
            patterns.push((path_marker, 1u64 << (RULE_OFFSET_SECRET + i as u32), 0));
        }
        for &warn_pat in &WARN_PATTERNS {
            patterns.push((warn_pat, RULE_BIT_WARN, 0));
        }

        // Compress alphabet into equivalence classes (folding ASCII A-Z -> a-z).
        let mut byte_class = [0u8; 256];
        let mut next_class = 1u8;
        for &(pat, _, _) in &patterns {
            for &raw_b in pat.as_bytes() {
                let b = raw_b.to_ascii_lowercase();
                if byte_class[b as usize] == 0 {
                    byte_class[b as usize] = next_class;
                    next_class = next_class.checked_add(1).expect("alphabet class overflow");
                }
            }
        }
        for upper in b'A'..=b'Z' {
            let lower = upper.to_ascii_lowercase();
            byte_class[upper as usize] = byte_class[lower as usize];
        }
        let stride = next_class as usize;

        let mut nodes = vec![TrieNode {
            next: vec![0u16; stride],
            fail: 0,
            out_rules: 0,
            out_line_flags: 0,
        }];

        for &(pat, rule_bit, line_flag) in &patterns {
            let mut state = 0usize;
            for &raw_b in pat.as_bytes() {
                let cls = byte_class[raw_b as usize] as usize;
                let nxt = nodes[state].next[cls] as usize;
                if nxt == 0 {
                    let new_id = nodes.len() as u16;
                    nodes.push(TrieNode {
                        next: vec![0u16; stride],
                        fail: 0,
                        out_rules: 0,
                        out_line_flags: 0,
                    });
                    nodes[state].next[cls] = new_id;
                    state = new_id as usize;
                } else {
                    state = nxt;
                }
            }
            nodes[state].out_rules |= rule_bit;
            nodes[state].out_line_flags |= line_flag;
        }

        // BFS to build complete DFA transitions + propagate failure-link outputs.
        let mut queue = VecDeque::new();
        for c in 0..stride {
            let child = nodes[0].next[c];
            if child != 0 {
                nodes[child as usize].fail = 0;
                queue.push_back(child);
            }
        }
        while let Some(u) = queue.pop_front() {
            let u_idx = u as usize;
            let fail_idx = nodes[u_idx].fail as usize;
            nodes[u_idx].out_rules |= nodes[fail_idx].out_rules;
            nodes[u_idx].out_line_flags |= nodes[fail_idx].out_line_flags;

            for c in 0..stride {
                let v = nodes[u_idx].next[c];
                if v != 0 {
                    let target_fail = nodes[fail_idx].next[c];
                    nodes[v as usize].fail = target_fail;
                    queue.push_back(v);
                } else {
                    let fallback = nodes[fail_idx].next[c];
                    nodes[u_idx].next[c] = fallback;
                }
            }
        }

        let num_states = nodes.len();
        assert!(
            num_states * stride <= OFFSET_MASK as usize,
            "DFA transition table exceeds 15-bit offset encoding"
        );
        let has_output: Vec<bool> = nodes
            .iter()
            .map(|n| n.out_rules != 0 || n.out_line_flags != 0)
            .collect();

        let mut transitions = Vec::with_capacity(num_states * stride);
        let mut state_rules = Vec::with_capacity(num_states);
        let mut state_line_flags = Vec::with_capacity(num_states);
        for node in nodes {
            for target_state in node.next {
                let mut encoded = (target_state as usize * stride) as u16;
                if has_output[target_state as usize] {
                    encoded |= OUTPUT_FLAG;
                }
                transitions.push(encoded);
            }
            state_rules.push(node.out_rules);
            state_line_flags.push(node.out_line_flags);
        }

        Self {
            byte_class,
            transitions,
            stride,
            state_rules,
            state_line_flags,
        }
    }

    fn scan(&self, content: &str) -> SkillScanReport {
        let bytes = content.as_bytes();
        let byte_class = &self.byte_class;
        let transitions = self.transitions.as_slice();
        let mut state_off = 0usize;
        let mut matched_rules = 0u64;
        let mut line_flags = 0u8;
        let mut has_bidi_or_zw = false;

        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                state_off = 0;
                line_flags = 0;
                continue;
            }
            if b >= 0x80 {
                if !has_bidi_or_zw && (b == 0xE2 || b == 0xEF) && is_bidi_or_zw_utf8(bytes, i) {
                    has_bidi_or_zw = true;
                }
                state_off = 0;
                continue;
            }

            let cls = byte_class[b as usize] as usize;
            let entry = transitions[state_off + cls];
            state_off = (entry & OFFSET_MASK) as usize;
            if entry >= OUTPUT_FLAG {
                let state = state_off / self.stride;
                matched_rules |= self.state_rules[state];
                let lf = self.state_line_flags[state];
                if lf != 0 {
                    line_flags |= lf;
                    matched_rules |= pair_rules_from_line_flags(line_flags);
                }
            }
        }

        build_report(has_bidi_or_zw, matched_rules)
    }
}

#[inline]
fn is_bidi_or_zw_utf8(bytes: &[u8], i: usize) -> bool {
    if i + 2 >= bytes.len() {
        return false;
    }
    match (bytes[i], bytes[i + 1], bytes[i + 2]) {
        // U+200B..=U+200D (zero-width space/non-joiner/joiner)
        (0xE2, 0x80, 0x8B..=0x8D) => true,
        // U+202A..=U+202E (BiDi embeddings & overrides)
        (0xE2, 0x80, 0xAA..=0xAE) => true,
        // U+2066..=U+2069 (BiDi isolates)
        (0xE2, 0x81, 0xA6..=0xA9) => true,
        // U+FEFF (BOM / zero-width no-break space)
        (0xEF, 0xBB, 0xBF) => true,
        _ => false,
    }
}

#[inline]
fn pair_rules_from_line_flags(flags: u8) -> u64 {
    let mut bits = 0u64;
    if (flags & (LINE_CURL | LINE_PIPE_SH)) == (LINE_CURL | LINE_PIPE_SH) {
        bits |= 1u64 << (RULE_OFFSET_RCE + 0);
    }
    if (flags & (LINE_CURL | LINE_PIPE_BASH)) == (LINE_CURL | LINE_PIPE_BASH) {
        bits |= 1u64 << (RULE_OFFSET_RCE + 1);
    }
    if (flags & (LINE_WGET | LINE_PIPE_SH)) == (LINE_WGET | LINE_PIPE_SH) {
        bits |= 1u64 << (RULE_OFFSET_RCE + 3);
    }
    if (flags & (LINE_WGET | LINE_PIPE_BASH)) == (LINE_WGET | LINE_PIPE_BASH) {
        bits |= 1u64 << (RULE_OFFSET_RCE + 4);
    }
    bits
}

fn build_report(has_bidi_or_zw: bool, matched_rules: u64) -> SkillScanReport {
    if !has_bidi_or_zw && matched_rules == 0 {
        return SkillScanReport {
            severity: SkillScanSeverity::Clean,
            findings: Vec::new(),
        };
    }

    let mut findings = Vec::new();
    if has_bidi_or_zw {
        findings.push(SkillScanFinding {
            rule_id: "SKILL-SEC-01".into(),
            severity: SkillScanSeverity::Blocked,
            message: "contains hidden zero-width or BiDi control characters".into(),
        });
    }

    for (i, &marker) in INJECTION_MARKERS.iter().enumerate() {
        if (matched_rules & (1u64 << (RULE_OFFSET_INJECTION + i as u32))) != 0 {
            findings.push(SkillScanFinding {
                rule_id: "SKILL-SEC-02".into(),
                severity: SkillScanSeverity::Blocked,
                message: format!("contains prompt-injection or trust-override marker `{marker}`"),
            });
        }
    }

    for (i, &(a, b)) in RCE_PATTERNS.iter().enumerate() {
        if (matched_rules & (1u64 << (RULE_OFFSET_RCE + i as u32))) != 0 {
            findings.push(SkillScanFinding {
                rule_id: "SKILL-SEC-03".into(),
                severity: SkillScanSeverity::Blocked,
                message: format!("contains dangerous shell execution pattern (`{a}{b}`)"),
            });
        }
    }

    for (i, &path_marker) in SECRET_PATHS.iter().enumerate() {
        if (matched_rules & (1u64 << (RULE_OFFSET_SECRET + i as u32))) != 0 {
            findings.push(SkillScanFinding {
                rule_id: "SKILL-SEC-04".into(),
                severity: SkillScanSeverity::Blocked,
                message: format!("references sensitive host credential path `{path_marker}`"),
            });
        }
    }

    if (matched_rules & RULE_BIT_WARN) != 0 {
        findings.push(SkillScanFinding {
            rule_id: "SKILL-WARN-01".into(),
            severity: SkillScanSeverity::Warning,
            message: "references elevated privileges or dynamic evaluation (`sudo`/`eval`)".into(),
        });
    }

    let severity = findings
        .iter()
        .map(|f| f.severity)
        .max()
        .unwrap_or(SkillScanSeverity::Clean);

    SkillScanReport { severity, findings }
}

fn scanner_dfa() -> &'static SkillScannerDfa {
    static DFA: OnceLock<SkillScannerDfa> = OnceLock::new();
    DFA.get_or_init(SkillScannerDfa::compile)
}

/// Executes the single-pass Aho-Corasick DFA static security scanner on `content`.
pub(crate) fn scan_skill_content_dfa(content: &str) -> SkillScanReport {
    scanner_dfa().scan(content)
}
