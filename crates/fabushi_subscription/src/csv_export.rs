use gpui_telegram_proto::BillingUsageExportRow;

/// Column header row emitted at the top of usage CSV exports.
pub const USAGE_CSV_HEADER: &str = "event_id,timestamp_rfc3339,workspace_id,user_id,api_key_id,session_id,provider_id,model_id,billing_source,input_tokens,output_tokens,reasoning_tokens,cache_read_tokens,cache_write_5m_tokens,cache_write_1h_tokens,list_cost_micros,charged_micros,allowance_ppm,ttft_ms,duration_ms";

/// Escapes a single CSV field according to RFC 4180.
///
/// Wraps the value in double quotes and doubles internal `"` characters whenever the value
/// contains a comma, double quote, carriage return, or newline.
pub fn csv_escape_field(field: &str) -> String {
    if field.contains([',', '"', '\r', '\n']) {
        let mut out = String::with_capacity(field.len() + 2);
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
                out.push('"');
            } else {
                out.push(ch);
            }
        }
        out.push('"');
        out
    } else {
        field.to_string()
    }
}

/// Formats metered billing usage rows as an RFC 4180 compliant CSV string with header row.
pub fn format_usage_csv(rows: &[BillingUsageExportRow]) -> String {
    let mut out = String::with_capacity(USAGE_CSV_HEADER.len() + 1 + rows.len() * 160);
    out.push_str(USAGE_CSV_HEADER);
    out.push('\n');

    for row in rows {
        let fields = [
            csv_escape_field(&row.event_id),
            csv_escape_field(&row.timestamp_rfc3339),
            csv_escape_field(&row.workspace_id),
            row.user_id.to_string(),
            csv_escape_field(row.api_key_id.as_deref().unwrap_or("")),
            csv_escape_field(row.session_id.as_deref().unwrap_or("")),
            csv_escape_field(&row.provider_id),
            csv_escape_field(&row.model_id),
            csv_escape_field(&row.billing_source),
            row.input_tokens.to_string(),
            row.output_tokens.to_string(),
            row.reasoning_tokens.to_string(),
            row.cache_read_tokens.to_string(),
            row.cache_write_5m_tokens.to_string(),
            row.cache_write_1h_tokens.to_string(),
            row.list_cost_micros.to_string(),
            row.charged_micros.to_string(),
            row.allowance_ppm.to_string(),
            row.ttft_ms.map(|v| v.to_string()).unwrap_or_default(),
            row.duration_ms.map(|v| v.to_string()).unwrap_or_default(),
        ];
        out.push_str(&fields.join(","));
        out.push('\n');
    }

    out
}
