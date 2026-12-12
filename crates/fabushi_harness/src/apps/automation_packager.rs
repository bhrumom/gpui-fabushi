//! Deterministic Standard Automation Plugin Packager (`fabushi_harness::apps::automation_packager`).
//!
//! Turns any `DurableWorkflow`, `WorkflowRecord`, standalone script (Python PEP 723 / Shell / Node),
//! or cross-platform `logic/plugin.wasm` automation — with optional `SKILL.md` and optional
//! `ui/web/index.html` or `ui/schema.json` — into a verified standard `.zip` plugin package that
//! passes `normalize_plugin_archive_for_local_install` and Stage-1 `run_preflight_fapp` 100%.

use std::collections::BTreeMap;

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::archive_automations::{
    AUTOMATIONS_MANIFEST_PATH, FABUSHI_AUTOMATIONS_SCHEMA_V1, PluginAutomationSpec,
    classify_automation_runtime, discover_plugin_automations, discover_plugin_scripts,
    package_requires_desktop_execution, scan_automation_spec_safety, scan_script_content_safety,
};
use super::archive_ingest::sanitize_slug;
use super::archive_synth::all_platforms;
use super::category::normalize_miniapp_category;
use super::manifest::{
    AppAuthorSpec, AppCapabilitiesSpec, AppCompatSpec, AppContributions, AppDistributionKind,
    AppEntrypointsSpec, AppNetworkPolicy, AppPlatform, AppSourceTrack, AppStoreListingSpec,
    AppTrustTier, FABUSHI_APP_SCHEMA_V1, FABUSHI_HOST_API_VERSION, FabushiAppManifestV1,
    NavRailContribution, SkillContribution, is_valid_app_id, is_valid_app_slug,
};
use super::package::{
    FappPackageBuilder, FappVerificationPolicy, INTEGRITY_PATH, MANIFEST_PATH, PackageError,
    SIGNATURE_PATH, inspect_and_verify_fapp,
};
use crate::scheduler::{MisfirePolicy, ScheduleSpec};
use crate::skills::scan_skill_content;
use crate::workflows::{DurableWorkflow, FlowNodeKind, RunOp, WorkflowExecutionMode, WorkflowRecord};

/// Builder request for packaging one or more automations (plus optional `SKILL.md`, `ui/`,
/// `scripts/`, and `logic/plugin.wasm`) into a canonical standard `.zip` plugin archive.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationPluginPackageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_author_name")]
    pub author_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_url: Option<String>,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default)]
    pub trust_tier: AppTrustTier,
    #[serde(default)]
    pub automations: Vec<PluginAutomationSpec>,
    #[serde(default)]
    pub scripts: BTreeMap<String, Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_markdown: Option<String>,
    #[serde(default)]
    pub ui_web_files: BTreeMap<String, Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logic_wasm: Option<Vec<u8>>,
    #[serde(default)]
    pub network_allow_hosts: Vec<String>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default)]
    pub optional_capabilities: Vec<String>,
    #[serde(default)]
    pub extra_files: BTreeMap<String, Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_bot_user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_bot_username: Option<String>,
    #[serde(default)]
    pub auto_generate_miniapp_ui: bool,
}

fn default_version() -> String {
    "0.1.0".to_string()
}

fn default_author_name() -> String {
    "Community Developer".to_string()
}

fn default_category() -> String {
    "productivity".to_string()
}

/// Output produced by [`package_automation_plugin`].
#[derive(Debug, Clone)]
pub struct PackagedAutomationPlugin {
    pub manifest: FabushiAppManifestV1,
    pub zip_bytes: Vec<u8>,
    pub package_sha256: String,
    pub file_count: usize,
    pub requires_desktop: bool,
    pub has_ui: bool,
}

impl AutomationPluginPackageRequest {
    /// Creates a request from an existing [`DurableWorkflow`], extracting inline `ShellScript`
    /// bodies into clean readable `scripts/<node_id>.<ext>` files inside the archive.
    pub fn from_durable_workflow(
        workflow: &DurableWorkflow,
        mode: WorkflowExecutionMode,
        schedule: Option<ScheduleSpec>,
        misfire_policy: MisfirePolicy,
        deliver_to_chat: bool,
    ) -> Self {
        let slug = sanitize_slug(&workflow.workflow_id, "automation");
        let description = if workflow.description.trim().is_empty() {
            format!("{} — Fabushi zero-token automation plugin", workflow.name)
        } else {
            workflow.description.clone()
        };

        let mut scripts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut single_script_meta: Option<(String, String, Vec<String>, BTreeMap<String, String>, Option<u64>)> =
            None;
        let mut non_trigger_ops_count = 0usize;

        for node in &workflow.nodes {
            if let FlowNodeKind::Run { ops, .. } = &node.kind {
                for (op_idx, op) in ops.iter().enumerate() {
                    non_trigger_ops_count += 1;
                    if let RunOp::ShellScript {
                        program,
                        args,
                        interpreter,
                        inline_script,
                        env,
                        timeout_secs,
                        ..
                    } = op
                    {
                        if let Some(code) = inline_script {
                            let interp = interpreter
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    let p = program.trim();
                                    (!p.is_empty()).then_some(p)
                                })
                                .unwrap_or("sh");
                            let ext = ext_for_interpreter(interp);
                            let safe_node = sanitize_slug(&node.id, "step");
                            let rel_path = if op_idx == 0 {
                                format!("scripts/{safe_node}.{ext}")
                            } else {
                                format!("scripts/{safe_node}_{op_idx}.{ext}")
                            };
                            scripts.insert(rel_path.clone(), code.as_bytes().to_vec());
                            single_script_meta = Some((
                                rel_path,
                                interp.to_string(),
                                args.clone(),
                                env.clone(),
                                *timeout_secs,
                            ));
                        }
                    }
                }
            } else if !matches!(node.kind, FlowNodeKind::Trigger { .. }) {
                non_trigger_ops_count += 1;
            }
        }

        let is_pure_single_script =
            non_trigger_ops_count == 1 && scripts.len() == 1 && single_script_meta.is_some();
        let spec = if is_pure_single_script {
            let (script_path, interp, args, env, timeout_secs) =
                single_script_meta.expect("checked is_some");
            PluginAutomationSpec {
                id: workflow.workflow_id.clone(),
                name: workflow.name.clone(),
                description: description.clone(),
                mode,
                schedule,
                misfire_policy,
                enabled: true,
                deliver_to_chat,
                script_path: Some(script_path),
                interpreter: Some(interp),
                args,
                env,
                timeout_secs,
                wasm_scheduled: false,
                default_params: Value::Null,
                required_secrets: Vec::new(),
                workflow: None,
            }
        } else {
            PluginAutomationSpec {
                id: workflow.workflow_id.clone(),
                name: workflow.name.clone(),
                description: description.clone(),
                mode,
                schedule,
                misfire_policy,
                enabled: true,
                deliver_to_chat,
                script_path: None,
                interpreter: None,
                args: Vec::new(),
                env: BTreeMap::new(),
                timeout_secs: None,
                wasm_scheduled: false,
                default_params: Value::Null,
                required_secrets: Vec::new(),
                workflow: Some(workflow.clone()),
            }
        };

        Self {
            app_id: Some(format!("community.automation.{slug}")),
            slug: Some(slug),
            name: workflow.name.clone(),
            version: default_version(),
            description,
            author_name: default_author_name(),
            author_url: None,
            category: default_category(),
            trust_tier: AppTrustTier::LocalDev,
            automations: vec![spec],
            scripts,
            skill_markdown: None,
            ui_web_files: BTreeMap::new(),
            ui_schema: None,
            logic_wasm: None,
            network_allow_hosts: Vec::new(),
            required_capabilities: Vec::new(),
            optional_capabilities: Vec::new(),
            extra_files: BTreeMap::new(),
            companion_bot_user_id: None,
            companion_bot_username: None,
            auto_generate_miniapp_ui: false,
        }
    }

    /// Creates a request from a standalone zero-token script (e.g. Python PEP 723 or Bash).
    pub fn from_script(
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
        script_rel_path: impl Into<String>,
        script_content: impl Into<String>,
        schedule: Option<ScheduleSpec>,
    ) -> Self {
        let id = id.into();
        let name = name.into();
        let description = description.into();
        let raw_rel = script_rel_path.into();
        let clean_rel = if raw_rel.starts_with("scripts/") {
            raw_rel
        } else {
            format!("scripts/{}", raw_rel.trim_start_matches("./"))
        };
        let content = script_content.into();
        let interp = super::archive_automations::infer_script_interpreter(&clean_rel, &content);
        let slug = sanitize_slug(&id, "automation");

        let mut scripts = BTreeMap::new();
        scripts.insert(clean_rel.clone(), content.into_bytes());

        let spec = PluginAutomationSpec {
            id,
            name: name.clone(),
            description: description.clone(),
            mode: WorkflowExecutionMode::ZeroTokenScript,
            schedule,
            misfire_policy: MisfirePolicy::default(),
            enabled: true,
            deliver_to_chat: false,
            script_path: Some(clean_rel),
            interpreter: Some(interp),
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout_secs: Some(60),
            wasm_scheduled: false,
            default_params: Value::Null,
            required_secrets: Vec::new(),
            workflow: None,
        };

        Self {
            app_id: Some(format!("community.automation.{slug}")),
            slug: Some(slug),
            name,
            version: default_version(),
            description,
            author_name: default_author_name(),
            author_url: None,
            category: default_category(),
            trust_tier: AppTrustTier::LocalDev,
            automations: vec![spec],
            scripts,
            skill_markdown: None,
            ui_web_files: BTreeMap::new(),
            ui_schema: None,
            logic_wasm: None,
            network_allow_hosts: Vec::new(),
            required_capabilities: Vec::new(),
            optional_capabilities: Vec::new(),
            extra_files: BTreeMap::new(),
            companion_bot_user_id: None,
            companion_bot_username: None,
            auto_generate_miniapp_ui: false,
        }
    }

    pub fn with_skill_markdown(mut self, skill_md: impl Into<String>) -> Self {
        self.skill_markdown = Some(skill_md.into());
        self
    }

    pub fn with_ui_web_index(mut self, index_html: impl Into<String>) -> Self {
        self.ui_web_files
            .insert("ui/web/index.html".to_string(), index_html.into().into_bytes());
        self
    }

    pub fn with_ui_schema(mut self, schema: Value) -> Self {
        self.ui_schema = Some(schema);
        self
    }

    pub fn with_logic_wasm(mut self, wasm_bytes: Vec<u8>) -> Self {
        self.logic_wasm = Some(wasm_bytes);
        self
    }

    pub fn with_network_allow_hosts(mut self, hosts: Vec<String>) -> Self {
        self.network_allow_hosts = hosts;
        self
    }

    pub fn with_trust_tier(mut self, tier: AppTrustTier) -> Self {
        self.trust_tier = tier;
        self
    }
}

/// Options for packaging a persisted [`WorkflowRecord`] into a standard `.zip` automation plugin
/// with optional Companion Bot metadata and auto-generated interactive Mini-App UI.
#[derive(Debug, Clone, Default)]
pub struct PackageWorkflowPluginOptions {
    pub skill_markdown: Option<String>,
    pub ui_web_files: BTreeMap<String, Vec<u8>>,
    pub ui_schema: Option<Value>,
    pub companion_bot_user_id: Option<i64>,
    pub companion_bot_username: Option<String>,
    pub auto_generate_miniapp_ui: bool,
}

/// Packages a [`WorkflowRecord`] into a verified standard `.zip` automation plugin using
/// [`PackageWorkflowPluginOptions`] (Companion Bot binding + auto-generated Mini-App UI).
pub fn package_workflow_record_as_plugin_with_options(
    record: &WorkflowRecord,
    options: PackageWorkflowPluginOptions,
    signer: Option<&SigningKey>,
) -> Result<PackagedAutomationPlugin, PackageError> {
    let key_id = signer.map(|sk| super::reviewer::key_id_for_verifying_key(&sk.verifying_key()));
    let signer_pair = signer.zip(key_id.as_deref());
    package_workflow_record_with_signer(record, options, signer_pair)
}

fn package_workflow_record_with_signer(
    record: &WorkflowRecord,
    options: PackageWorkflowPluginOptions,
    signer: Option<(&SigningKey, &str)>,
) -> Result<PackagedAutomationPlugin, PackageError> {
    let mut req = AutomationPluginPackageRequest::from_durable_workflow(
        &record.workflow,
        record.mode,
        record.schedule.clone(),
        record.misfire_policy.clone(),
        record.deliver_to_chat,
    );
    if !record.name.trim().is_empty() {
        req.name = record.name.clone();
    }
    if !record.description.trim().is_empty() {
        req.description = record.description.clone();
    }
    req.skill_markdown = options.skill_markdown;
    req.ui_web_files = options.ui_web_files;
    req.ui_schema = options.ui_schema;
    req.companion_bot_user_id = options.companion_bot_user_id;
    req.companion_bot_username = options.companion_bot_username;
    req.auto_generate_miniapp_ui = options.auto_generate_miniapp_ui;
    package_automation_plugin(req, signer)
}

/// Convenience 1-call packager turning any persisted [`WorkflowRecord`] into a verified standard `.zip` plugin.
pub fn package_workflow_record_as_plugin(
    record: &WorkflowRecord,
    skill_markdown: Option<String>,
    ui_web_index: Option<String>,
    ui_schema: Option<Value>,
    signer: Option<(&SigningKey, &str)>,
) -> Result<PackagedAutomationPlugin, PackageError> {
    let mut ui_web_files = BTreeMap::new();
    if let Some(html) = ui_web_index {
        ui_web_files.insert("ui/web/index.html".to_string(), html.into_bytes());
    }
    package_workflow_record_with_signer(
        record,
        PackageWorkflowPluginOptions {
            skill_markdown,
            ui_web_files,
            ui_schema,
            companion_bot_user_id: None,
            companion_bot_username: None,
            auto_generate_miniapp_ui: false,
        },
        signer,
    )
}

/// Produces a deterministic, verified standard `.zip` automation plugin archive that passes
/// `normalize_plugin_archive_for_local_install` and Stage-1 `run_preflight_fapp`.
pub fn package_automation_plugin(
    req: AutomationPluginPackageRequest,
    signer: Option<(&SigningKey, &str)>,
) -> Result<PackagedAutomationPlugin, PackageError> {
    if req.automations.is_empty() {
        return Err(PackageError::InvalidWorkflow {
            path: AUTOMATIONS_MANIFEST_PATH.to_string(),
            reason: "at least one automation spec is required to package an automation plugin"
                .to_string(),
        });
    }

    let clean_name = req.name.trim();
    let name = if clean_name.chars().filter(|c| !c.is_whitespace()).count() >= 2 {
        clean_name.to_string()
    } else {
        "Fabushi Automation".to_string()
    };
    let slug = req
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| is_valid_app_slug(s))
        .map(str::to_string)
        .unwrap_or_else(|| sanitize_slug(&name, "automation"));
    let app_id = req
        .app_id
        .as_deref()
        .map(str::trim)
        .filter(|s| is_valid_app_id(s))
        .map(str::to_string)
        .unwrap_or_else(|| format!("community.automation.{slug}"));

    if req.trust_tier != AppTrustTier::Official
        && (app_id == "com.fabushi" || app_id.starts_with("com.fabushi."))
    {
        return Err(PackageError::SecurityScanBlocked {
            reasons: vec![
                "non-official automation plugin cannot use reserved `com.fabushi.*` namespace"
                    .to_string(),
            ],
        });
    }

    let description = {
        let d = req.description.trim();
        if d.chars().filter(|c| !c.is_whitespace()).count() >= 10 {
            d.to_string()
        } else {
            format!("{name} — Fabushi zero-token automation plugin package")
        }
    };

    // Assemble virtual file map and run full static safety checks before building the ZIP.
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (rel, bytes) in req.scripts {
        let clean_rel = if rel.starts_with("scripts/") {
            rel
        } else {
            format!("scripts/{}", rel.trim_start_matches("./"))
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| PackageError::SecurityScanBlocked {
            reasons: vec![format!("{clean_rel}: bundled script must be valid UTF-8")],
        })?;
        let issues = scan_script_content_safety(&clean_rel, text);
        if !issues.is_empty() {
            return Err(PackageError::SecurityScanBlocked {
                reasons: issues
                    .into_iter()
                    .map(|i| format!("{}: [{}] {}", i.path, i.rule_id, i.message))
                    .collect(),
            });
        }
        files.insert(clean_rel, bytes);
    }

    if let Some(wasm_bytes) = req.logic_wasm {
        files.insert("logic/plugin.wasm".to_string(), wasm_bytes);
    }

    if let Some(skill_md) = req.skill_markdown {
        let scan = scan_skill_content(&skill_md);
        if scan.is_blocked() {
            return Err(PackageError::SecurityScanBlocked {
                reasons: scan.blocking_reasons(),
            });
        }
        files.insert("SKILL.md".to_string(), skill_md.into_bytes());
    }

    let clean_bot_username = req
        .companion_bot_username
        .as_deref()
        .map(|s| s.trim().trim_start_matches('@').trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let had_custom_ui_files = !req.ui_web_files.is_empty();
    let mut web_index: Option<String> = None;
    for (raw_rel, bytes) in req.ui_web_files {
        let rel = if raw_rel.starts_with("ui/web/") {
            raw_rel
        } else {
            format!("ui/web/{}", raw_rel.trim_start_matches("./"))
        };
        if rel == "ui/web/index.html" {
            web_index = Some(rel.clone());
        }
        files.insert(rel, bytes);
    }
    if web_index.is_none() {
        web_index = files
            .keys()
            .find(|p| p.starts_with("ui/web/") && (p.ends_with(".html") || p.ends_with(".htm")))
            .cloned();
    }

    let ui_schema_path = if let Some(schema_val) = req.ui_schema {
        if !schema_val.is_object() {
            return Err(PackageError::InvalidUiSchema {
                path: "ui/schema.json".to_string(),
                reason: "ui/schema.json root must be a JSON object".to_string(),
            });
        }
        let encoded = serde_json::to_vec_pretty(&schema_val)
            .map_err(|e| PackageError::InvalidUiSchema {
                path: "ui/schema.json".to_string(),
                reason: e.to_string(),
            })?;
        files.insert("ui/schema.json".to_string(), encoded);
        Some("ui/schema.json".to_string())
    } else {
        None
    };

    if req.auto_generate_miniapp_ui && !had_custom_ui_files && ui_schema_path.is_none() {
        let html = super::automation_miniapp_ui::synthesize_automation_miniapp_html(
            &name,
            &description,
            &req.version,
            &app_id,
            clean_bot_username.as_deref(),
            &req.automations,
        );
        files.insert("ui/web/index.html".to_string(), html);
        web_index = Some("ui/web/index.html".to_string());
    }

    for (rel, bytes) in req.extra_files {
        if matches!(
            rel.as_str(),
            MANIFEST_PATH | INTEGRITY_PATH | SIGNATURE_PATH | AUTOMATIONS_MANIFEST_PATH
        ) {
            continue;
        }
        files.insert(rel, bytes);
    }

    // Validate all automation specs against bundled scripts/WASM before serializing automations.json.
    let mut safety_blockers = Vec::new();
    for spec in &req.automations {
        for issue in scan_automation_spec_safety(AUTOMATIONS_MANIFEST_PATH, spec, &files) {
            safety_blockers.push(format!("{}: [{}] {}", issue.path, issue.rule_id, issue.message));
        }
    }
    if !safety_blockers.is_empty() {
        return Err(PackageError::SecurityScanBlocked {
            reasons: safety_blockers,
        });
    }

    let automations_doc = json!({
        "schema": FABUSHI_AUTOMATIONS_SCHEMA_V1,
        "automations": req.automations,
    });
    let automations_bytes =
        serde_json::to_vec_pretty(&automations_doc).map_err(|e| PackageError::InvalidWorkflow {
            path: AUTOMATIONS_MANIFEST_PATH.to_string(),
            reason: e.to_string(),
        })?;
    files.insert(AUTOMATIONS_MANIFEST_PATH.to_string(), automations_bytes);

    let discovered_scripts = discover_plugin_scripts(&files)?;
    let discovered_automations = discover_plugin_automations(&files, &slug)?;
    let requires_desktop =
        package_requires_desktop_execution(&discovered_automations, &discovered_scripts)
            || req
                .automations
                .iter()
                .any(|s| classify_automation_runtime(s).requires_desktop());
    let platforms = if requires_desktop {
        vec![AppPlatform::Desktop]
    } else {
        all_platforms()
    };

    let has_ui = web_index.is_some() || ui_schema_path.is_some();
    let logic_wasm_path = files
        .contains_key("logic/plugin.wasm")
        .then(|| "logic/plugin.wasm".to_string());
    let web_dir = web_index
        .as_deref()
        .and_then(|p| p.rsplit_once('/').map(|(d, _)| d.to_string()));

    let mut required_caps = req.required_capabilities;
    if (logic_wasm_path.is_some() || web_index.is_some())
        && !required_caps.iter().any(|c| c == "storage.local")
    {
        required_caps.push("storage.local".to_string());
    }
    let mut optional_caps = req.optional_capabilities;
    if !required_caps.iter().any(|c| c == "theme.read")
        && !optional_caps.iter().any(|c| c == "theme.read")
    {
        optional_caps.push("theme.read".to_string());
    }
    if has_ui
        && !required_caps.iter().any(|c| c == "workflow.trigger")
        && !optional_caps.iter().any(|c| c == "workflow.trigger")
    {
        optional_caps.push("workflow.trigger".to_string());
    }

    let mut skills = Vec::new();
    if files.contains_key("SKILL.md") {
        skills.push(SkillContribution {
            slug: slug.clone(),
            path: "SKILL.md".to_string(),
        });
    }
    let nav_rail = if has_ui {
        vec![NavRailContribution {
            id: "main".to_string(),
            title: name.clone(),
            icon: "sparkles".to_string(),
            order: None,
        }]
    } else {
        Vec::new()
    };
    let compat = clean_bot_username.map(|bot_username| AppCompatSpec {
        bot_username: Some(bot_username),
        short_name: Some(slug.clone()),
        peer_types: vec!["private".to_string()],
    });

    let manifest = FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: app_id,
        slug,
        name: name.clone(),
        version: req.version,
        description: description.clone(),
        author: AppAuthorSpec {
            name: if req.author_name.trim().is_empty() {
                default_author_name()
            } else {
                req.author_name.trim().to_string()
            },
            url: req.author_url,
            public_key_id: None,
            creator_bot_user_id: req.companion_bot_user_id,
        },
        license: None,
        icon: None,
        icon_emoji: Some("⚡".to_string()),
        category: normalize_miniapp_category(&req.category),
        trust_tier: req.trust_tier,
        min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
        target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
        platforms,
        i18n: BTreeMap::new(),
        entry: AppEntrypointsSpec {
            logic_wasm: logic_wasm_path,
            ui_schema: ui_schema_path,
            web_dir,
            web_index,
            fallback_web_url: None,
        },
        capabilities: AppCapabilitiesSpec {
            required: required_caps,
            optional: optional_caps,
        },
        network: AppNetworkPolicy {
            allow_hosts: req.network_allow_hosts,
            allow_subdomains: false,
            allow_localhost: false,
        },
        contributions: AppContributions {
            nav_rail,
            skills,
            ..AppContributions::default()
        },
        compat,
        distribution_kind: AppDistributionKind::FappBundle,
        hosted_web: None,
        listing: Some(AppStoreListingSpec {
            tagline: Some(description.chars().take(80).collect()),
            tags: vec!["automation".to_string()],
            screenshots: Vec::new(),
            release_notes: Some("Packaged with Fabushi Standard Automation Plugin Packager.".to_string()),
            privacy_disclosure: Some(
                "Audited zero-token automation plugin verified by Fabushi static scanner."
                    .to_string(),
            ),
            source_track: AppSourceTrack::SdkUploaded,
            review_badge: None,
            repository_url: None,
            allow_remix: true,
            forked_from: None,
        }),
        source_policy: None,
        monetization: None,
        interactive: None,
    };

    let mut builder = FappPackageBuilder::new(manifest)?;
    for (rel, bytes) in files {
        builder.add_file(&rel, bytes)?;
    }
    let zip_bytes = match signer {
        Some((sk, key_id)) => builder.build_signed(sk, key_id)?,
        None => builder.build_unsigned()?,
    };

    let mut verify_policy = FappVerificationPolicy::default();
    if req.trust_tier == AppTrustTier::LocalDev {
        verify_policy.allow_unsigned_local_dev = true;
    } else if signer.is_some() && req.trust_tier == AppTrustTier::Community {
        verify_policy.allow_self_signed_community = true;
    }
    let verified = inspect_and_verify_fapp(&zip_bytes, &verify_policy)?;

    Ok(PackagedAutomationPlugin {
        manifest: verified.manifest,
        zip_bytes,
        package_sha256: verified.package_sha256,
        file_count: verified.files.len(),
        requires_desktop,
        has_ui,
    })
}

fn ext_for_interpreter(interpreter: &str) -> &'static str {
    let lower = interpreter.trim().to_ascii_lowercase();
    if lower.contains("python") {
        "py"
    } else if lower.contains("node") || lower.contains("deno") || lower.contains("bun") {
        "mjs"
    } else if lower.contains("ruby") {
        "rb"
    } else if lower.contains("bash") {
        "bash"
    } else if lower.contains("zsh") {
        "zsh"
    } else {
        "sh"
    }
}
