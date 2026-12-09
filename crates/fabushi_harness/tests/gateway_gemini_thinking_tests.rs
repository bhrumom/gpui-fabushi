use fabushi_harness::gateway::{
    UnifiedMessage, UnifiedRequest, UnifiedRole, build_gemini_generate_content_payload,
    gemini_model_uses_thinking_level, rewrite_gemini_payload_thinking_config_for_400,
    thinking_budget_to_gemini_level,
};
use serde_json::json;

fn sample_request(model: &str, thinking_budget_tokens: Option<usize>) -> UnifiedRequest {
    UnifiedRequest {
        model: model.to_string(),
        system_prompt: String::new(),
        messages: vec![UnifiedMessage {
            role: UnifiedRole::User,
            content: "Summarize recent work and publish a Moment".to_string(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning: None,
            images: Vec::new(),
            audio: Vec::new(),
        }],
        tools: Vec::new(),
        temperature: None,
        max_tokens: None,
        thinking_budget_tokens,
        stream: false,
    }
}

#[test]
fn gemini_model_generation_detection_routes_3_and_4_to_thinking_level() {
    assert!(!gemini_model_uses_thinking_level("gemini-2.5-pro"));
    assert!(!gemini_model_uses_thinking_level("gemini-2.5-flash"));
    assert!(!gemini_model_uses_thinking_level("gemini-2.0-flash"));
    assert!(!gemini_model_uses_thinking_level("gemini-exp-1206"));
    assert!(!gemini_model_uses_thinking_level("custom-vertex-alias"));

    assert!(gemini_model_uses_thinking_level("gemini-3-pro-preview"));
    assert!(gemini_model_uses_thinking_level("gemini-3.1-pro-preview"));
    assert!(gemini_model_uses_thinking_level("gemini-3-flash-preview"));
    assert!(gemini_model_uses_thinking_level("gemini-3.8-flash"));
    assert!(gemini_model_uses_thinking_level("gemini-4-argon"));
    assert!(gemini_model_uses_thinking_level("gemini-4-neon"));
    assert!(gemini_model_uses_thinking_level("gemini-4-hydrogen"));
    assert!(gemini_model_uses_thinking_level("models/gemini-4-argon"));
    assert!(gemini_model_uses_thinking_level(
        "publishers/google/models/gemini-3.1-pro-preview"
    ));
    assert!(gemini_model_uses_thinking_level("auto/gemini-3.8-flash"));
}

#[test]
fn budget_to_level_maps_to_universal_low_medium_high_without_minimal() {
    assert_eq!(thinking_budget_to_gemini_level(128), "LOW");
    assert_eq!(thinking_budget_to_gemini_level(256), "LOW");
    assert_eq!(thinking_budget_to_gemini_level(1024), "LOW");
    assert_eq!(thinking_budget_to_gemini_level(4096), "MEDIUM");
    assert_eq!(thinking_budget_to_gemini_level(12_288), "HIGH");
}

#[test]
fn build_gemini_payload_uses_thinking_level_for_gemini_3_and_4_and_budget_for_2_5() {
    let g4 = build_gemini_generate_content_payload(&sample_request("gemini-4-argon", Some(1024)));
    assert_eq!(
        g4["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "LOW"
    );
    assert!(
        g4["generationConfig"]["thinkingConfig"]
            .get("thinkingBudget")
            .is_none(),
        "Gemini 4 must never receive thinkingBudget: {g4}"
    );
    assert_eq!(
        g4["generationConfig"]["thinkingConfig"]["includeThoughts"],
        true
    );

    let g3 = build_gemini_generate_content_payload(&sample_request(
        "gemini-3.1-pro-preview",
        Some(12_288),
    ));
    assert_eq!(
        g3["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "HIGH"
    );
    assert!(
        g3["generationConfig"]["thinkingConfig"]
            .get("thinkingBudget")
            .is_none()
    );

    let g25 = build_gemini_generate_content_payload(&sample_request("gemini-2.5-pro", Some(4096)));
    assert_eq!(
        g25["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        4096
    );
    assert!(
        g25["generationConfig"]["thinkingConfig"]
            .get("thinkingLevel")
            .is_none()
    );

    let no_think = build_gemini_generate_content_payload(&sample_request("gemini-4-argon", None));
    assert!(
        no_think.get("generationConfig").is_none(),
        "omitted thinking must not emit thinkingConfig: {no_think}"
    );
    let zero_think =
        build_gemini_generate_content_payload(&sample_request("gemini-4-argon", Some(0)));
    assert!(zero_think.get("generationConfig").is_none());
}

#[test]
fn rewrite_gemini_payload_handles_vertex_400_budget_and_level_errors_including_cloudcode_envelope() {
    let bare_budget = json!({
        "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
        "generationConfig": {
            "thinkingConfig": {
                "thinkingBudget": 1024,
                "includeThoughts": true
            }
        }
    });
    let err_budget = r#"{"error":{"code":400,"message":"Thinking budget is not supported for this model. Use thinking level instead. See https://ai.google.dev/gemini-api/docs/thinking"}}"#;
    let rewritten = rewrite_gemini_payload_thinking_config_for_400(&bare_budget, err_budget, Some(1024))
        .expect("must rewrite thinkingBudget -> thinkingLevel");
    assert_eq!(
        rewritten["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "LOW"
    );
    assert!(
        rewritten["generationConfig"]["thinkingConfig"]
            .get("thinkingBudget")
            .is_none()
    );
    // Re-running on already-rewritten payload returns None to avoid retry loops.
    assert!(rewrite_gemini_payload_thinking_config_for_400(&rewritten, err_budget, Some(1024)).is_none());

    // Cloud Code Assist envelope (`request.generationConfig.thinkingConfig`)
    let cca_envelope = json!({
        "model": "gemini-next",
        "project": "demo",
        "request": {
            "contents": [],
            "generationConfig": {
                "thinkingConfig": {
                    "thinkingBudget": 12288,
                    "includeThoughts": true
                }
            }
        }
    });
    let cca_rewritten =
        rewrite_gemini_payload_thinking_config_for_400(&cca_envelope, err_budget, Some(12288))
            .expect("must rewrite Cloud Code Assist envelope");
    assert_eq!(
        cca_rewritten["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "HIGH"
    );
    assert!(
        cca_rewritten["request"]["generationConfig"]["thinkingConfig"]
            .get("thinkingBudget")
            .is_none()
    );

    // Unsupported thinkingLevel drops thinkingConfig cleanly.
    let level_err = r#"{"error":{"code":400,"message":"Thinking level is not supported for this model."}}"#;
    let stripped = rewrite_gemini_payload_thinking_config_for_400(&rewritten, level_err, None)
        .expect("must drop unsupported thinkingConfig");
    assert!(stripped.get("generationConfig").is_none());

    // Unrelated HTTP 400 errors are untouched.
    assert!(
        rewrite_gemini_payload_thinking_config_for_400(
            &bare_budget,
            "Invalid JSON payload received",
            Some(1024),
        )
        .is_none()
    );
}
