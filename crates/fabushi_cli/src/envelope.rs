use crate::error::CliError;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct CliOutcome {
    pub stdout: String,
    pub exit_code: i32,
}

impl CliOutcome {
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self {
            stdout: stdout.into(),
            exit_code: 0,
        }
    }

    pub fn with_exit_code(stdout: impl Into<String>, exit_code: i32) -> Self {
        Self {
            stdout: stdout.into(),
            exit_code,
        }
    }
}

/// Formats a Unix UTC timestamp (`secs`, `nanos`) as RFC 3339 (`YYYY-MM-DDTHH:MM:SS.nnnnnnnnnZ`)
/// using Howard Hinnant's proleptic Gregorian `civil_from_days` algorithm with zero 3P deps.
pub(crate) fn format_unix_rfc3339(secs: u64, nanos: u32) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{nanos:09}Z")
}

pub fn now_timestamp() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_unix_rfc3339(dur.as_secs(), dur.subsec_nanos())
}

pub fn ok_envelope(data: Value) -> Value {
    json!({
        "success": true,
        "data": data,
        "error": Value::Null,
        "timestamp": now_timestamp(),
    })
}

pub fn err_envelope(code: &str, message: &str) -> Value {
    json!({
        "success": false,
        "data": Value::Null,
        "error": {
            "code": code,
            "message": message,
        },
        "timestamp": now_timestamp(),
    })
}

pub fn format_json(val: &Value, pretty: bool) -> Result<String, CliError> {
    if pretty {
        serde_json::to_string_pretty(val)
    } else {
        serde_json::to_string(val)
    }
    .map_err(|e| CliError::Execution(format!("Failed to serialize JSON output: {e}")))
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut chars = needle.chars();
    let Some(mut cur) = chars.next() else {
        return true;
    };
    for ch in haystack.chars() {
        if ch == cur {
            if let Some(next_ch) = chars.next() {
                cur = next_ch;
            } else {
                return true;
            }
        }
    }
    false
}

fn score_node_match(node: &Value, query_lower: &str) -> Option<u32> {
    let field = |k: &str| {
        node.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase()
    };
    let node_id = field("node_id");
    let display_name = field("display_name");
    let device_id = field("device_id");
    let host = field("host");
    let ip_address = field("ip_address");
    let os_name = field("os_name");

    let base_score = if node_id == query_lower
        || (!device_id.is_empty() && device_id == query_lower)
        || display_name == query_lower
    {
        400
    } else if display_name.starts_with(query_lower)
        || node_id.starts_with(query_lower)
        || (!device_id.is_empty() && device_id.starts_with(query_lower))
        || (!host.is_empty() && host.starts_with(query_lower))
    {
        300
    } else if display_name.contains(query_lower) {
        220
    } else if node_id.contains(query_lower)
        || (!device_id.is_empty() && device_id.contains(query_lower))
        || (!host.is_empty() && host.contains(query_lower))
        || ip_address.contains(query_lower)
        || os_name.contains(query_lower)
    {
        200
    } else if is_subsequence(query_lower, &display_name) || is_subsequence(query_lower, &node_id) {
        100
    } else {
        return None;
    };

    let online_bonus = u32::from(node.get("online").and_then(|v| v.as_bool()).unwrap_or(false)) * 10;
    let current_bonus = u32::from(
        node.get("is_current_device")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    );
    Some(base_score + online_bonus + current_bonus)
}

pub fn fuzzy_match_node(nodes: &[Value], pattern: &str) -> Result<Value, CliError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(CliError::Validation(
            "Fuzzy match pattern '--m' cannot be empty. Pass a non-empty device name, host, or node_id substring (run 'fabushi device list' to see available devices).".into(),
        ));
    }
    let query_lower = trimmed.to_ascii_lowercase();

    let mut scored: Vec<(u32, &Value)> = nodes
        .iter()
        .filter_map(|node| score_node_match(node, &query_lower).map(|score| (score, node)))
        .collect();

    if scored.is_empty() {
        return Err(CliError::Validation(format!(
            "No Fabushi device matched pattern '--m {trimmed}' (searched {} device(s)). Remediation: run 'fabushi device list' to inspect available node_id / display_name values.",
            nodes.len()
        )));
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0));
    let top_score = scored[0].0;
    let tied: Vec<&Value> = scored
        .iter()
        .take_while(|(score, _)| *score == top_score)
        .map(|(_, node)| *node)
        .collect();

    if tied.len() > 1 {
        let labels: Vec<String> = tied
            .iter()
            .map(|node| {
                let name = node
                    .get("display_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                let id = node.get("node_id").and_then(|v| v.as_str()).unwrap_or("-");
                format!("{name} ({id})")
            })
            .collect();
        return Err(CliError::Validation(format!(
            "Ambiguous pattern '--m {trimmed}' matched multiple Fabushi devices: {}. Remediation: pass a more specific '--m <pattern>' or an exact <node_id>.",
            labels.join(", ")
        )));
    }

    Ok(tied[0].clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_unix_rfc3339_vectors() {
        assert_eq!(format_unix_rfc3339(0, 0), "1970-01-01T00:00:00.000000000Z");
        // Leap day: 2024-02-29T23:59:59.123456789Z (1709251199)
        assert_eq!(
            format_unix_rfc3339(1_709_251_199, 123_456_789),
            "2024-02-29T23:59:59.123456789Z"
        );
        // 2026-12-05T14:20:37.000000000Z (1796480437)
        assert_eq!(
            format_unix_rfc3339(1_796_480_437, 0),
            "2026-12-05T14:20:37.000000000Z"
        );
        let live = now_timestamp();
        assert!(live.ends_with('Z') && live.contains('T') && live.len() == 30);
    }

    #[test]
    fn test_fuzzy_match_node_ranking_and_ambiguity() {
        let nodes = vec![
            json!({
                "node_id": "local:1:mbp",
                "display_name": "MacBook Pro",
                "online": true,
                "is_current_device": true
            }),
            json!({
                "node_id": "cloud:1:ubuntu",
                "display_name": "Prod Ubuntu Box",
                "host": "10.0.0.5",
                "online": true,
                "is_current_device": false
            }),
            json!({
                "node_id": "local:2:mini",
                "display_name": "Mac Mini",
                "online": false,
                "is_current_device": false
            }),
        ];

        // Subsequence match: mbp -> MacBook Pro
        let m1 = fuzzy_match_node(&nodes, "mbp").unwrap();
        assert_eq!(m1["node_id"], "local:1:mbp");

        // Substring match: ubuntu -> Prod Ubuntu Box
        let m2 = fuzzy_match_node(&nodes, "ubuntu").unwrap();
        assert_eq!(m2["node_id"], "cloud:1:ubuntu");

        // Online preference when both match prefix "mac"
        let m3 = fuzzy_match_node(&nodes, "mac").unwrap();
        assert_eq!(m3["node_id"], "local:1:mbp");

        // Empty or no match errors cleanly
        assert!(fuzzy_match_node(&nodes, "").is_err());
        assert!(fuzzy_match_node(&nodes, "windows-missing").is_err());
    }
}
