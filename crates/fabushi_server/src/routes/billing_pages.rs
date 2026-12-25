use axum::{
    Router,
    extract::Query,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
struct BillingPageQuery {
    #[serde(default)]
    order_id: Option<String>,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
}

/// Public browser landing pages for Stripe/external checkout redirects and self-service portal fallback.
pub fn router() -> Router<std::sync::Arc<crate::server::AppState>> {
    Router::new()
        .route("/billing/success", get(billing_success_page))
        .route("/billing/cancel", get(billing_cancel_page))
        .route("/billing/portal", get(billing_portal_page))
}

/// Strictly escapes HTML special characters to prevent reflected XSS in landing pages.
pub(crate) fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            '/' => out.push_str("&#x2F;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Restricts query parameter tokens interpolated into `fabushi://` deep-link URLs to safe ASCII
/// identifier characters `[A-Za-z0-9_-]` (max 96 chars) so no URI/attribute injection is possible.
fn sanitize_deeplink_token(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn truncate_display(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(max_chars).collect();
    Some(escape_html(&truncated))
}

fn html_response(html: String) -> Response {
    let mut resp = (StatusCode::OK, html).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'",
        ),
    );
    resp
}

fn render_page(
    title: &str,
    badge: &str,
    badge_class: &str,
    heading: &str,
    lead: &str,
    detail_rows_html: &str,
    primary_href: &str,
    primary_label: &str,
    footnote: &str,
) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{title}</title>
  <style>
    :root {{
      color-scheme: light dark;
      --bg: #f6f7f9;
      --card: #ffffff;
      --border: #e4e7ec;
      --text: #101828;
      --muted: #475467;
      --accent: #2563eb;
      --accent-hover: #1d4ed8;
      --ok-bg: #ecfdf3;
      --ok-fg: #027a48;
      --warn-bg: #fffaeb;
      --warn-fg: #b54708;
      --info-bg: #eff8ff;
      --info-fg: #175cd3;
      --row-bg: #f9fafb;
    }}
    @media (prefers-color-scheme: dark) {{
      :root {{
        --bg: #0b0f17;
        --card: #121826;
        --border: #1f2937;
        --text: #f3f4f6;
        --muted: #9ca3af;
        --accent: #3b82f6;
        --accent-hover: #2563eb;
        --ok-bg: rgba(16, 185, 129, 0.14);
        --ok-fg: #34d399;
        --warn-bg: rgba(245, 158, 11, 0.14);
        --warn-fg: #fbbf24;
        --info-bg: rgba(59, 130, 246, 0.14);
        --info-fg: #60a5fa;
        --row-bg: #171f30;
      }}
    }}
    * {{ box-sizing: border-box; }}
    body {{
      margin: 0;
      min-height: 100vh;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 24px;
      background: var(--bg);
      color: var(--text);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
      line-height: 1.5;
    }}
    .card {{
      width: 100%;
      max-width: 520px;
      background: var(--card);
      border: 1px solid var(--border);
      border-radius: 16px;
      padding: 32px;
      box-shadow: 0 12px 32px rgba(15, 23, 42, 0.08);
    }}
    .brand {{
      font-size: 13px;
      font-weight: 600;
      letter-spacing: 0.06em;
      text-transform: uppercase;
      color: var(--muted);
      margin-bottom: 14px;
    }}
    .badge {{
      display: inline-block;
      padding: 4px 10px;
      border-radius: 999px;
      font-size: 12px;
      font-weight: 600;
      margin-bottom: 14px;
    }}
    .badge.ok {{ background: var(--ok-bg); color: var(--ok-fg); }}
    .badge.warn {{ background: var(--warn-bg); color: var(--warn-fg); }}
    .badge.info {{ background: var(--info-bg); color: var(--info-fg); }}
    h1 {{
      margin: 0 0 10px;
      font-size: 24px;
      font-weight: 700;
      letter-spacing: -0.02em;
    }}
    p.lead {{
      margin: 0 0 20px;
      font-size: 15px;
      color: var(--muted);
    }}
    .details {{
      background: var(--row-bg);
      border: 1px solid var(--border);
      border-radius: 12px;
      padding: 14px 16px;
      margin-bottom: 22px;
      font-size: 13px;
    }}
    .detail-row {{
      display: flex;
      justify-content: space-between;
      gap: 12px;
      padding: 4px 0;
    }}
    .detail-label {{ color: var(--muted); }}
    .detail-value {{
      font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      word-break: break-all;
      text-align: right;
    }}
    .steps {{
      margin: 0 0 22px;
      padding-left: 18px;
      color: var(--muted);
      font-size: 14px;
    }}
    .steps li {{ margin-bottom: 6px; }}
    .actions {{
      display: flex;
      flex-wrap: wrap;
      gap: 12px;
      margin-bottom: 16px;
    }}
    .btn {{
      display: inline-flex;
      align-items: center;
      justify-content: center;
      padding: 11px 18px;
      border-radius: 10px;
      font-size: 14px;
      font-weight: 600;
      text-decoration: none;
      background: var(--accent);
      color: #ffffff;
    }}
    .btn:hover {{ background: var(--accent-hover); }}
    .footnote {{
      margin: 0;
      font-size: 12px;
      color: var(--muted);
    }}
  </style>
</head>
<body>
  <main class="card">
    <div class="brand">Fabushi Cloud Billing</div>
    <span class="badge {badge_class}">{badge}</span>
    <h1>{heading}</h1>
    <p class="lead">{lead}</p>
    {detail_rows_html}
    <div class="actions">
      <a class="btn" href="{primary_href}">{primary_label}</a>
    </div>
    <p class="footnote">{footnote}</p>
  </main>
</body>
</html>
"#
    )
}

async fn billing_success_page(Query(query): Query<BillingPageQuery>) -> Response {
    let order_display = truncate_display(query.order_id.as_deref(), 128);
    let session_display = truncate_display(query.session_id.as_deref(), 128);

    let mut details = String::new();
    if order_display.is_some() || session_display.is_some() {
        details.push_str(r#"<div class="details">"#);
        if let Some(ref oid) = order_display {
            details.push_str(&format!(
                r#"<div class="detail-row"><span class="detail-label">Order ID</span><span class="detail-value">{oid}</span></div>"#
            ));
        }
        if let Some(ref sid) = session_display {
            details.push_str(&format!(
                r#"<div class="detail-row"><span class="detail-label">Session</span><span class="detail-value">{sid}</span></div>"#
            ));
        }
        details.push_str("</div>");
    }

    let deeplink = match sanitize_deeplink_token(query.order_id.as_deref()) {
        Some(safe_oid) => format!("fabushi://billing/success?order_id={safe_oid}"),
        None => "fabushi://billing/success".to_string(),
    };

    let html = render_page(
        "Payment Confirmed — Fabushi",
        "Payment Confirmed",
        "ok",
        "Thank you for your purchase",
        "Your Fabushi AI subscription or credit top-up has been confirmed. Your workspace balance and plan limits update automatically.",
        &details,
        &deeplink,
        "Return to Fabushi",
        "You can safely close this browser tab once the Fabushi desktop app opens.",
    );
    html_response(html)
}

async fn billing_cancel_page(Query(query): Query<BillingPageQuery>) -> Response {
    let order_display = truncate_display(query.order_id.as_deref(), 128);
    let details = match order_display {
        Some(ref oid) => format!(
            r#"<div class="details"><div class="detail-row"><span class="detail-label">Order ID</span><span class="detail-value">{oid}</span></div></div>"#
        ),
        None => String::new(),
    };

    let deeplink = match sanitize_deeplink_token(query.order_id.as_deref()) {
        Some(safe_oid) => format!("fabushi://billing/cancel?order_id={safe_oid}"),
        None => "fabushi://billing/cancel".to_string(),
    };

    let html = render_page(
        "Checkout Cancelled — Fabushi",
        "Checkout Cancelled",
        "warn",
        "Payment was not completed",
        "No charge has been made to your account. You can return to Fabushi at any time to choose another payment method or plan.",
        &details,
        &deeplink,
        "Return to Fabushi",
        "Need help? Open Settings &rarr; Billing inside the Fabushi desktop app to view available payment rails and redeem codes.",
    );
    html_response(html)
}

async fn billing_portal_page(Query(query): Query<BillingPageQuery>) -> Response {
    let ws_display = truncate_display(query.workspace_id.as_deref(), 128);
    let mut body_block = String::new();
    if let Some(ref ws) = ws_display {
        body_block.push_str(&format!(
            r#"<div class="details"><div class="detail-row"><span class="detail-label">Workspace</span><span class="detail-value">{ws}</span></div></div>"#
        ));
    }
    body_block.push_str(
        r#"<ol class="steps">
      <li>Open the <strong>Fabushi</strong> desktop app and navigate to <strong>Settings &rarr; Billing</strong>.</li>
      <li>Manage your <strong>Go / Go Plus / Go Team</strong> plan, purchase 30/90/365-day time passes, or top up prepaid USD credits.</li>
      <li>Toggle <strong>Extra Usage</strong>, configure monthly workspace budgets, generate scoped <code>fb_sk_*</code> API keys, or redeem gift codes.</li>
      <li>Export itemized CSV/JSON usage invoices directly from the Usage &amp; Invoices panel.</li>
    </ol>"#,
    );

    let deeplink = match sanitize_deeplink_token(query.workspace_id.as_deref()) {
        Some(safe_ws) => format!("fabushi://billing/portal?workspace_id={safe_ws}"),
        None => "fabushi://billing/portal".to_string(),
    };

    let html = render_page(
        "Self-Service Billing Center — Fabushi",
        "Self-Service Billing",
        "info",
        "Manage your Fabushi workspace billing",
        "Stripe hosted billing portal is not enabled for this workspace. All subscription, credit, invoice, and API key controls are available directly in the Fabushi app.",
        &body_block,
        &deeplink,
        "Open Fabushi Billing Center",
        "For enterprise invoicing or manual adjustments, contact your self-hosted Fabushi server administrator.",
    );
    html_response(html)
}
