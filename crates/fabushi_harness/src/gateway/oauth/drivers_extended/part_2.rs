use super::*;

/// Probes local zero-auth inference runtimes (Ollama `/api/tags`, LM Studio `/v1/models`,
/// vLLM `/v1/models`) concurrently with short timeouts. Offline runtimes cleanly report
/// `reachable: false` without failing overall discovery.
pub async fn discover_local_runtimes(
    client: &reqwest::Client,
    overrides: Option<&LocalRuntimeOverrides>,
) -> Vec<DiscoveredLocalRuntime> {
    let timeout = Duration::from_millis(
        overrides
            .and_then(|o| o.probe_timeout_ms)
            .unwrap_or(1_500)
            .max(100),
    );
    let ollama_url = overrides
        .and_then(|o| o.ollama_base_url.as_deref())
        .unwrap_or(OLLAMA_DEFAULT_BASE_URL);
    let lmstudio_url = overrides
        .and_then(|o| o.lmstudio_base_url.as_deref())
        .unwrap_or(LMSTUDIO_DEFAULT_BASE_URL);
    let vllm_url = overrides
        .and_then(|o| o.vllm_base_url.as_deref())
        .unwrap_or(VLLM_DEFAULT_BASE_URL);

    let (ollama, lmstudio, vllm) = tokio::join!(
        probe_single_local_runtime(client, "ollama", ollama_url, "/api/tags", true, timeout),
        probe_single_local_runtime(
            client,
            "lmstudio",
            lmstudio_url,
            "/v1/models",
            true,
            timeout
        ),
        probe_single_local_runtime(client, "vllm", vllm_url, "/v1/models", false, timeout),
    );
    vec![ollama, lmstudio, vllm]
}

#[derive(Debug, Clone)]
pub struct RevokeRequest {
    pub integration_id: String,
    pub token: String,
    pub token_type_hint: Option<String>,
    pub client_id: Option<String>,
    pub instance_url: Option<String>,
    pub endpoint_override: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeReport {
    pub integration_id: String,
    pub endpoint: Option<String>,
    pub attempted: bool,
    pub succeeded: bool,
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

pub fn default_revoke_endpoint_for_integration(
    integration_id: &str,
    instance_url: Option<&str>,
) -> Option<String> {
    match integration_id.trim().to_ascii_lowercase().as_str() {
        "chatgpt" | "openai-chatgpt" | "openai" => {
            Some("https://auth.openai.com/oauth/revoke".to_string())
        }
        "google-ai-plan" => Some("https://oauth2.googleapis.com/revoke".to_string()),
        "gitlab" => Some(gitlab_revoke_url(
            instance_url.unwrap_or(GITLAB_DEFAULT_INSTANCE_URL),
        )),
        "xai" => Some(XAI_REVOKE_URL.to_string()),
        "digitalocean" => Some(DIGITALOCEAN_REVOKE_URL.to_string()),
        _ => None,
    }
}

/// Best-effort remote OAuth token revocation with a strict 5-second timeout.
/// Never returns a fatal error on network outages — records a non-blocking warning instead
/// so local credential deletion can proceed cleanly.
pub async fn revoke_provider_credential(
    client: &reqwest::Client,
    req: &RevokeRequest,
) -> RevokeReport {
    let endpoint = req.endpoint_override.clone().or_else(|| {
        default_revoke_endpoint_for_integration(&req.integration_id, req.instance_url.as_deref())
    });
    let Some(url) = endpoint else {
        return RevokeReport {
            integration_id: req.integration_id.clone(),
            endpoint: None,
            attempted: false,
            succeeded: true,
            http_status: None,
            warning: None,
        };
    };

    let mut form: BTreeMap<&str, String> = BTreeMap::new();
    form.insert("token", req.token.clone());
    if let Some(ref hint) = req.token_type_hint {
        form.insert("token_type_hint", hint.clone());
    }
    if let Some(ref cid) = req.client_id {
        form.insert("client_id", cid.clone());
    }

    let send_res = tokio::time::timeout(
        Duration::from_secs(REVOKE_TIMEOUT_SECS),
        client.post(&url).form(&form).send(),
    )
    .await;

    match send_res {
        Ok(Ok(resp)) => {
            let status = resp.status().as_u16();
            let ok = resp.status().is_success();
            RevokeReport {
                integration_id: req.integration_id.clone(),
                endpoint: Some(url),
                attempted: true,
                succeeded: ok,
                http_status: Some(status),
                warning: if ok {
                    None
                } else {
                    Some(format!("remote revoke returned HTTP {status}"))
                },
            }
        }
        Ok(Err(e)) => RevokeReport {
            integration_id: req.integration_id.clone(),
            endpoint: Some(url),
            attempted: true,
            succeeded: false,
            http_status: None,
            warning: Some(format!("remote revoke transport error: {e}")),
        },
        Err(_) => RevokeReport {
            integration_id: req.integration_id.clone(),
            endpoint: Some(url),
            attempted: true,
            succeeded: false,
            http_status: None,
            warning: Some(format!(
                "remote revoke timed out after {REVOKE_TIMEOUT_SECS}s"
            )),
        },
    }
}
