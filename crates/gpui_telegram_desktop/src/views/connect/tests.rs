//! Unit tests for `views/connect/` (`OC-F28`):
//! - Popular/All search catalog coverage across Fabushi, ChatGPT, Codex, Claude, Copilot,
//!   Google AI Ultra, OpenCode, SuperGrok, OpenRouter, GitLab, Azure/Bedrock/Vertex, Ollama/LM Studio
//! - Dynamic conditional `FormField` evaluation (`when` predicates)
//! - `ConnectMachine` backdrop guard, orphan-attempt cancellation, Attempt fencing, and
//!   remote auto-expanded Paste Redirect wrong-state resilience
//! - Multi-Account Manager switch/rename/confirm-revoke-with-fallback
//! - Well-Known URL normalization, `magpie://import`, and legacy `auth.json` parsing

use std::collections::BTreeMap;

use gpui_telegram_client::{
    CredentialSummaryDto, DeleteCredentialResponse, IntegrationConnectMethod,
    IntegrationConnectMethodKind, IntegrationFormField, IntegrationFormFieldType,
    IntegrationFormOption, IntegrationFormPredicate, IntegrationViewDto,
};
use opencode_core::{ConnectEffect, ConnectEvent, ConnectState, DialogSize};
use serde_json::json;

use crate::theme::{TdesktopThemeMode, TdesktopThemePalette};

use super::accounts::{
    normalize_wellknown_url_input, parse_import_input, ImportPayloadPreview, MultiAccountState,
};
use super::catalog::{
    filter_integrations, is_remote_server_url, normalize_integration_view_list, ConnectCatalogTab,
};
use super::forms::{seed_form_defaults, validate_dynamic_form, visible_form_fields};
use super::modal::ConnectProviderModal;

fn sample_integration(id: &str, name: &str, popular: bool) -> IntegrationViewDto {
    IntegrationViewDto {
        id: id.to_string(),
        name: name.to_string(),
        description: Some(format!("{name} integration")),
        popular,
        methods: vec![IntegrationConnectMethod {
            id: "oauth".to_string(),
            kind: IntegrationConnectMethodKind::OAuth,
            label: format!("Sign in with {name}"),
            description: None,
            mode: None,
            paste: true,
            fields: vec![],
            env_vars: vec![],
            command: vec![],
        }],
        connections: vec![],
        connected_count: 0,
        active_credential_id: None,
        resolved_config: None,
    }
}

fn sample_cred(id: &str, int_id: &str, label: &str, active: bool, ts: i64) -> CredentialSummaryDto {
    CredentialSummaryDto {
        id: id.to_string(),
        credential_id: id.to_string(),
        integration_id: int_id.to_string(),
        label: label.to_string(),
        value_kind: "oauth".to_string(),
        method_id: "oauth".to_string(),
        active,
        metadata: BTreeMap::new(),
        email: Some(format!("{id}@example.com")),
        account_id: None,
        expires_at_ms: None,
        has_refresh_token: true,
        has_dpop_key: false,
        created_at_ms: ts,
        updated_at_ms: ts,
    }
}

#[test]
fn catalog_popular_all_and_search_cover_required_providers() {
    let raw = vec![
        sample_integration("ollama", "Ollama (Local)", false),
        sample_integration("lmstudio", "LM Studio (Local)", false),
        sample_integration("xai", "xAI SuperGrok", false),
        sample_integration("gitlab", "GitLab Duo", false),
        sample_integration("azure", "Azure OpenAI", false),
        sample_integration("amazon-bedrock", "Amazon Bedrock", false),
        sample_integration("google-vertex", "Google Vertex AI", false),
        sample_integration("fabushi", "Fabushi Cloud", true),
        sample_integration("opencode-go", "OpenCode Go", true),
        sample_integration("chatgpt", "Sign in with ChatGPT", true),
        sample_integration("openai", "OpenAI / Codex", true),
        sample_integration("anthropic", "Anthropic Claude", true),
        sample_integration("github-copilot", "GitHub Copilot", true),
        sample_integration("google-ai-plan", "Google AI Ultra Plan", true),
        sample_integration("openrouter", "OpenRouter", true),
    ];
    let sorted = normalize_integration_view_list(raw);
    let popular = filter_integrations(&sorted, ConnectCatalogTab::Popular, "");
    assert_eq!(popular.len(), 8);
    assert_eq!(popular[0].id, "fabushi");

    let all = filter_integrations(&sorted, ConnectCatalogTab::All, "");
    assert_eq!(all.len(), 15);

    // Searching finds extended providers even when Popular tab is active
    assert_eq!(
        filter_integrations(&sorted, ConnectCatalogTab::Popular, "supergrok")[0].id,
        "xai"
    );
    assert_eq!(
        filter_integrations(&sorted, ConnectCatalogTab::Popular, "lm studio")[0].id,
        "lmstudio"
    );
    assert_eq!(
        filter_integrations(&sorted, ConnectCatalogTab::Popular, "bedrock")[0].id,
        "amazon-bedrock"
    );
}

#[test]
fn dynamic_conditional_form_evaluates_when_predicates() {
    let fields = vec![
        IntegrationFormField {
            id: "deploymentType".to_string(),
            label: "Deployment".to_string(),
            description: None,
            field_type: IntegrationFormFieldType::Select,
            required: true,
            hidden: false,
            default_value: Some(json!("github.com")),
            placeholder: None,
            options: vec![
                IntegrationFormOption {
                    value: "github.com".to_string(),
                    label: "GitHub.com".to_string(),
                },
                IntegrationFormOption {
                    value: "enterprise".to_string(),
                    label: "GitHub Enterprise".to_string(),
                },
            ],
            when: None,
        },
        IntegrationFormField {
            id: "enterpriseUrl".to_string(),
            label: "Enterprise Host URL".to_string(),
            description: None,
            field_type: IntegrationFormFieldType::Text,
            required: true,
            hidden: false,
            default_value: None,
            placeholder: Some("https://github.company.com".to_string()),
            options: vec![],
            when: Some(IntegrationFormPredicate::Equals {
                field: "deploymentType".to_string(),
                value: json!("enterprise"),
            }),
        },
    ];

    let mut answers = seed_form_defaults(&fields);
    assert_eq!(visible_form_fields(&fields, &answers).len(), 1);
    assert!(validate_dynamic_form(&fields, &answers).is_ok());

    answers.insert("deploymentType".to_string(), json!("enterprise"));
    assert_eq!(visible_form_fields(&fields, &answers).len(), 2);
    assert!(validate_dynamic_form(&fields, &answers).is_err());

    answers.insert(
        "enterpriseUrl".to_string(),
        json!("https://github.corp.example"),
    );
    let validated = validate_dynamic_form(&fields, &answers).expect("valid enterprise form");
    assert_eq!(
        validated.get("enterpriseUrl"),
        Some(&json!("https://github.corp.example"))
    );
}

#[test]
fn connect_modal_machine_guards_backdrop_orphan_cancel_and_remote_paste() {
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x5288C1, 14, 12);
    let mut modal = ConnectProviderModal::new(pal, "en");
    assert_eq!(modal.dialog_size, DialogSize::Large);
    assert_eq!(modal.dialog_dimensions(), (680.0, 600.0));
    assert!(!is_remote_server_url("http://127.0.0.1:8080"));
    assert!(is_remote_server_url("https://connect.ombhrum.com"));

    modal.hydrate_catalog(vec![sample_integration("openai", "OpenAI / Codex", true)], vec![]);
    assert_eq!(*modal.machine.state(), ConnectState::Choosing);

    let effects = modal.machine.step(ConnectEvent::SelectMethod {
        provider_id: "openai".to_string(),
        method_id: "chatgpt-browser".to_string(),
        requires_form: false,
    });
    let attempt = match &effects[0] {
        ConnectEffect::BeginConnect { attempt, .. } => *attempt,
        other => panic!("expected BeginConnect, got {other:?}"),
    };
    assert!(modal.is_authorizing());
    assert!(modal.machine.step(ConnectEvent::BackdropClicked).is_empty());

    let oauth_fx = modal.machine.step(ConnectEvent::OauthStarted {
        attempt,
        provider_id: "openai".to_string(),
        attempt_id: "att_42".to_string(),
        url: "https://auth.openai.com/oauth/authorize?state=st_42".to_string(),
        user_code: None,
        paste_supported: true,
        is_remote: true,
    });
    assert!(matches!(oauth_fx.as_slice(), [ConnectEffect::OpenBrowserUrl(_)]));
    assert!(modal.machine.should_auto_expand_paste());

    // Wrong-state paste rejection keeps Waiting state intact with inline paste error
    let reject_fx = modal.machine.step(ConnectEvent::PasteRedirectRejected {
        attempt,
        message: "state_mismatch".to_string(),
    });
    assert!(matches!(
        reject_fx.as_slice(),
        [ConnectEffect::ShowPasteError(m)] if m == "state_mismatch"
    ));
    assert!(matches!(modal.machine.state(), ConnectState::Waiting { .. }));

    // Navigating back cancels the orphaned OAuth attempt
    let back_fx = modal.machine.step(ConnectEvent::NavigateBack);
    assert!(matches!(
        back_fx.as_slice(),
        [ConnectEffect::CancelOrphanAttempt { attempt_id, .. }] if attempt_id == "att_42"
    ));
}

#[test]
fn multi_account_manager_requires_confirm_and_activates_fallback_account() {
    let mut mgr = MultiAccountState::default();
    mgr.sync_credentials(vec![
        sample_cred("cred_1", "openai", "Work Plus", true, 100),
        sample_cred("cred_2", "openai", "Personal Pro", false, 200),
    ]);

    assert!(mgr.request_remove_account("cred_1"));
    assert_eq!(mgr.pending_remove_credential_id.as_deref(), Some("cred_1"));
    assert!(mgr.confirming_remove_is_active);

    let confirmed = mgr.confirm_remove_account();
    assert_eq!(confirmed.as_deref(), Some("cred_1"));

    let fallback = mgr.apply_delete_result(&DeleteCredentialResponse {
        ok: true,
        deleted_credential_id: "cred_1".to_string(),
        integration_id: "openai".to_string(),
        was_active: true,
        fallback_active_credential_id: Some("cred_2".to_string()),
        revoke: None,
    });
    assert_eq!(fallback.as_deref(), Some("cred_2"));
    assert_eq!(mgr.credentials.len(), 1);
    assert!(mgr.credentials[0].active);
}

#[test]
fn wellknown_and_import_parsers_validate_inputs() {
    assert_eq!(
        normalize_wellknown_url_input("https://ai.company.com/.well-known/opencode").unwrap(),
        "https://ai.company.com"
    );
    assert!(normalize_wellknown_url_input("file:///etc/passwd").is_err());

    match parse_import_input("magpie://import?preset=deepseek&key=sk-test-123").unwrap() {
        ImportPayloadPreview::MagpieImportLink(spec) => {
            assert_eq!(spec.id, "deepseek");
            assert_eq!(spec.api_key.as_deref(), Some("sk-test-123"));
        }
        other => panic!("expected MagpieImportLink, got {other:?}"),
    }

    let legacy_json = r#"{"openai": {"type": "api", "key": "sk-legacy-99"}}"#;
    match parse_import_input(legacy_json).unwrap() {
        ImportPayloadPreview::OpenCodeCredentialsJson {
            format_label,
            credential_count,
            ..
        } => {
            assert_eq!(credential_count, 1);
            assert!(format_label.contains("Fabushi"));
            assert!(format_label.contains("OpenCode"));
        }
        other => panic!("expected OpenCodeCredentialsJson, got {other:?}"),
    }
}

#[test]
fn first_party_fabushi_and_canonical_id_mapping_separate_external_opencode() {
    use super::catalog::{
        builtin_id_to_integration_ids, builtin_id_to_primary_integration_id, catalog_hints_for,
        integration_id_to_builtin_id, integration_matches_builtin, is_first_party_integration,
        provider_icon_key,
    };

    // First-party Fabushi metadata & icon
    let fab = catalog_hints_for("fabushi").expect("fabushi hints");
    assert_eq!(fab.icon_key, "fabushi");
    assert_eq!(fab.badge_zh, "官方订阅");
    assert_eq!(fab.badge_en, "First-Party");
    assert!(is_first_party_integration("fabushi"));
    assert_eq!(provider_icon_key("fabushi"), "fabushi");

    // External OpenCode / OpenCode Go must NOT claim fabushi alias or first-party status
    for ext_id in ["opencode", "opencode-go"] {
        let hints = catalog_hints_for(ext_id).expect("external opencode hints");
        assert_eq!(hints.icon_key, "opencode");
        assert_eq!(hints.badge_zh, "外部订阅");
        assert_eq!(hints.badge_en, "External");
        assert!(!hints.aliases.contains("fabushi"));
        assert!(!is_first_party_integration(ext_id));
    }

    // Searching "fabushi" must surface fabushi, NOT opencode-go
    let items = normalize_integration_view_list(vec![
        sample_integration("fabushi", "Fabushi Cloud / Go", true),
        sample_integration("opencode-go", "OpenCode Go", true),
        sample_integration("opencode", "OpenCode", true),
    ]);
    let hits = filter_integrations(&items, ConnectCatalogTab::All, "fabushi");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "fabushi");

    // Canonical bidirectional ID mapping
    assert_eq!(integration_id_to_builtin_id("openai"), Some("codex"));
    assert_eq!(integration_id_to_builtin_id("chatgpt"), Some("codex"));
    assert_eq!(integration_id_to_builtin_id("anthropic"), Some("claude"));
    assert_eq!(integration_id_to_builtin_id("claude-agent"), Some("claude"));
    assert_eq!(integration_id_to_builtin_id("xai"), Some("grok"));
    assert_eq!(integration_id_to_builtin_id("google-ai-plan"), Some("antigravity"));
    assert_eq!(integration_id_to_builtin_id("google-vertex"), Some("antigravity"));
    assert_eq!(integration_id_to_builtin_id("github-copilot"), Some("copilot"));
    assert_eq!(integration_id_to_builtin_id("fabushi"), Some("fabushi"));

    assert_eq!(builtin_id_to_integration_ids("codex"), &["openai", "chatgpt"]);
    assert_eq!(builtin_id_to_integration_ids("claude"), &["anthropic", "claude-agent"]);
    assert_eq!(builtin_id_to_integration_ids("grok"), &["xai"]);
    assert_eq!(
        builtin_id_to_integration_ids("antigravity"),
        &["google-ai-plan", "google-vertex"]
    );
    assert_eq!(builtin_id_to_primary_integration_id("fabushi"), Some("fabushi"));
    assert!(integration_matches_builtin("openai", "codex"));
    assert!(integration_matches_builtin("chatgpt", "codex"));
    assert!(integration_matches_builtin("claude-agent", "claude"));
    assert!(integration_matches_builtin("google-ai-plan", "antigravity"));

    // MultiAccountState filters across canonical family aliases
    let mut mgr = MultiAccountState::default();
    mgr.sync_credentials(vec![
        sample_cred("c1", "openai", "Work OpenAI", true, 100),
        sample_cred("c2", "chatgpt", "Personal ChatGPT", false, 200),
        sample_cred("c3", "anthropic", "Claude Max", true, 300),
    ]);
    let codex_accts = mgr.accounts_for_integration(Some("codex"));
    assert_eq!(codex_accts.len(), 2);
}
