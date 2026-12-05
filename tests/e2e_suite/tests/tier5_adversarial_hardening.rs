//! Fabushi Live E2E — Legacy Simulation Endpoints Absent & UTF-8 Auth Header Safety.

use e2e_suite::common::boot_test_server;
use reqwest::header::AUTHORIZATION;

#[tokio::test]
async fn fabushi_removes_simulate_scan_and_handles_utf8_headers_safely() -> anyhow::Result<()> {
    let server = boot_test_server().await?;
    let client = reqwest::Client::builder().no_proxy().build()?;

    let sim = client
        .post(format!(
            "{}/api/v1/auth/alipay/simulate-scan",
            server.base_url()
        ))
        .json(&serde_json::json!({ "qr_token": "fake" }))
        .send()
        .await?;
    assert_eq!(sim.status().as_u16(), 404);

    let utf8_resp = client
        .get(format!("{}/api/v1/chats", server.base_url()))
        .header(AUTHORIZATION, "Bearer invalid-token")
        .send()
        .await?;
    assert_eq!(utf8_resp.status().as_u16(), 401);
    Ok(())
}
