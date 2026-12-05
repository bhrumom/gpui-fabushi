use std::fmt::Write as _;

use gpui_telegram_proto::BillingUsageExportRow;

/// Column header row emitted at the top of usage CSV exports.
pub const USAGE_CSV_HEADER: &str = "event_id,timestamp_rfc3339,workspace_id,user_id,api_key_id,session_id,provider_id,model_id,billing_source,input_tokens,output_tokens,reasoning_tokens,cache_read_tokens,cache_write_5m_tokens,cache_write_1h_tokens,list_cost_micros,charged_micros,allowance_ppm,ttft_ms,duration_ms";

fn push_escaped(out: &mut String, field: &str) {
    if field.contains([',', '"', '\r', '\n']) {
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

/// Escapes a single CSV field according to RFC 4180.
///
/// Wraps the value in double quotes and doubles internal `"` characters whenever the value
/// contains a comma, double quote, carriage return, or newline.
pub fn csv_escape_field(field: &str) -> String {
    let mut out = String::with_capacity(field.len() + 2);
    push_escaped(&mut out, field);
    out
}

/// Formats metered billing usage rows as an RFC 4180 compliant CSV string with header row.
pub fn format_usage_csv(rows: &[BillingUsageExportRow]) -> String {
    let mut out = String::with_capacity(USAGE_CSV_HEADER.len() + 1 + rows.len() * 160);
    out.push_str(USAGE_CSV_HEADER);
    out.push('\n');

    for row in rows {
        push_escaped(&mut out, &row.event_id);
        out.push(',');
        push_escaped(&mut out, &row.timestamp_rfc3339);
        out.push(',');
        push_escaped(&mut out, &row.workspace_id);
        let _ = write!(out, ",{},", row.user_id);
        push_escaped(&mut out, row.api_key_id.as_deref().unwrap_or(""));
        out.push(',');
        push_escaped(&mut out, row.session_id.as_deref().unwrap_or(""));
        out.push(',');
        push_escaped(&mut out, &row.provider_id);
        out.push(',');
        push_escaped(&mut out, &row.model_id);
        out.push(',');
        push_escaped(&mut out, &row.billing_source);
        let _ = write!(
            out,
            ",{},{},{},{},{},{},{},{},{},",
            row.input_tokens,
            row.output_tokens,
            row.reasoning_tokens,
            row.cache_read_tokens,
            row.cache_write_5m_tokens,
            row.cache_write_1h_tokens,
            row.list_cost_micros,
            row.charged_micros,
            row.allowance_ppm,
        );
        if let Some(v) = row.ttft_ms {
            let _ = write!(out, "{v}");
        }
        out.push(',');
        if let Some(v) = row.duration_ms {
            let _ = write!(out, "{v}");
        }
        out.push('\n');
    }

    out
}
