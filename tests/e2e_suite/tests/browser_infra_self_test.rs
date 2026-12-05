//! Fabushi Browser E2E — Local Mock Fixture Server Self-Test.

use e2e_suite::browser_e2e_fixtures::{MockXServer, no_proxy_http_client};
use reqwest::StatusCode;
use serde_json::json;

#[tokio::test]
async fn mock_x_fixture_login_validation_self_test() {
    let server = MockXServer::start().await.expect("start MockXServer");
    let client = no_proxy_http_client();

    let login_page = client
        .get(server.url("/login"))
        .send()
        .await
        .expect("GET /login");
    assert_eq!(login_page.status(), StatusCode::OK);
    let html = login_page.text().await.expect("read html");
    assert!(html.contains("LoginForm_Login_Button"));

    let empty_resp = client
        .post(server.url("/login"))
        .json(&json!({}))
        .send()
        .await
        .expect("POST /login empty");
    assert_eq!(empty_resp.status(), StatusCode::BAD_REQUEST);
}
