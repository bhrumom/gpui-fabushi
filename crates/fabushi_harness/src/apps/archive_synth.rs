//! Manifest synthesis helpers turning plain Fabushi folders, Codex/Claude Agent Plugins,
//! static HTML web archives, and pure `SKILL.md` archives into validated `FabushiAppManifestV1`.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::archive_automations::PluginAutomationAsset;
use super::archive_ingest::{
    PluginHookSpec, PluginMcpServerSpec, PluginPackageKind, PluginSkillAsset, sanitize_slug,
};
use super::archive_metadata::ParsedAgentPluginMeta;
use super::category::normalize_miniapp_category;
use super::manifest::{
    AppAuthorSpec, AppCapabilitiesSpec, AppContributions, AppDistributionKind, AppEntrypointsSpec,
    AppNetworkPolicy, AppPlatform, AppSourceTrack, AppStoreListingSpec, AppTrustTier,
    FABUSHI_APP_SCHEMA_V1, FABUSHI_HOST_API_VERSION, FabushiAppManifestV1, HookContribution,
    NavRailContribution, SemVer, SkillContribution, is_valid_app_id, is_valid_app_slug,
    validate_manifest,
};
use super::package::PackageError;

pub(super) fn stem_from_filename_hint(hint: Option<&str>) -> Option<String> {
    let raw = hint?.trim();
    if raw.is_empty() {
        return None;
    }
    let basename = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let lower = basename.to_ascii_lowercase();
    let stripped = if lower.ends_with(".tar.gz") {
        &basename[..basename.len() - 7]
    } else if lower.ends_with(".fapp") {
        &basename[..basename.len() - 5]
    } else if lower.ends_with(".zip") || lower.ends_with(".tgz") || lower.ends_with(".tar") {
        &basename[..basename.len() - 4]
    } else {
        basename
    };
    let clean = stripped.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

pub(super) fn find_static_web_index(files: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    for preferred in [
        "ui/web/index.html",
        "index.html",
        "dist/index.html",
        "public/index.html",
        "web/index.html",
        "index.htm",
    ] {
        if files.contains_key(preferred) {
            return Some(preferred.to_string());
        }
    }
    let root_htmls: Vec<&String> = files
        .keys()
        .filter(|p| !p.contains('/') && (p.ends_with(".html") || p.ends_with(".htm")))
        .collect();
    if root_htmls.len() == 1 {
        return Some(root_htmls[0].clone());
    }
    None
}

pub(super) fn find_logic_wasm_path(files: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    if files.contains_key("logic/plugin.wasm") {
        return Some("logic/plugin.wasm".to_string());
    }
    files.keys().find(|p| p.ends_with(".wasm")).cloned()
}

fn extract_html_title(html_bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(html_bytes).ok()?;
    let lower = text.to_ascii_lowercase();
    let start_tag = lower.find("<title")?;
    let after_open = lower[start_tag..].find('>')? + start_tag + 1;
    let end_tag = lower[after_open..].find("</title>")? + after_open;
    let raw_title = text.get(after_open..end_tag)?.trim();
    let compact: String = raw_title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect();
    (!compact.is_empty()).then_some(compact)
}

fn normalize_semver_or_default(raw: Option<&str>) -> String {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "0.1.0".to_string();
    };
    let stripped = v.strip_prefix('v').or_else(|| v.strip_prefix('V')).unwrap_or(v);
    if SemVer::parse(stripped).is_some() {
        return stripped.to_string();
    }
    let parts: Vec<&str> = stripped.split('.').collect();
    if parts.len() == 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        let candidate = format!("{}.{}.0", parts[0], parts[1]);
        if SemVer::parse(&candidate).is_some() {
            return candidate;
        }
    }
    "0.1.0".to_string()
}

pub(super) fn all_platforms() -> Vec<AppPlatform> {
    vec![
        AppPlatform::Desktop,
        AppPlatform::Ios,
        AppPlatform::Android,
        AppPlatform::Web,
        AppPlatform::Extension,
    ]
}

fn platforms_for_execution(requires_desktop: bool) -> Vec<AppPlatform> {
    if requires_desktop {
        vec![AppPlatform::Desktop]
    } else {
        all_platforms()
    }
}

fn synthesize_overview_ui_schema(
    title: &str,
    description: &str,
    kind: PluginPackageKind,
    skills: &[PluginSkillAsset],
    mcp_servers: &[PluginMcpServerSpec],
    prompts: &[String],
) -> Vec<u8> {
    let mut widgets = vec![json!({
        "id": "plugin_kind",
        "kind": "Text",
        "label": "Plugin Type",
        "value": kind.display_label(false),
    })];
    if !skills.is_empty() {
        let list = skills
            .iter()
            .map(|s| format!("${} ({})", s.slug, s.title))
            .collect::<Vec<_>>()
            .join(", ");
        widgets.push(json!({
            "id": "plugin_skills",
            "kind": "Text",
            "label": "Bundled Skills",
            "value": list,
        }));
    }
    if !mcp_servers.is_empty() {
        let list = mcp_servers
            .iter()
            .map(|m| format!("{} [{}]", m.name, m.transport))
            .collect::<Vec<_>>()
            .join(", ");
        widgets.push(json!({
            "id": "plugin_mcp",
            "kind": "Text",
            "label": "MCP Servers",
            "value": list,
        }));
    }
    if let Some(first_prompt) = prompts.first() {
        widgets.push(json!({
            "id": "plugin_prompt",
            "kind": "Text",
            "label": "Try Asking",
            "value": first_prompt,
        }));
    }
    serde_json::to_vec_pretty(&json!({
        "schema": "fabushi.ui/v1",
        "title": title,
        "subtitle": description,
        "widgets": widgets,
    }))
    .unwrap_or_else(|_| b"{}".to_vec())
}

pub(super) fn parse_lenient_fabushi_manifest(
    raw: &[u8],
    fallback_slug: &str,
    fallback_name: &str,
    target_trust_tier: AppTrustTier,
    requires_desktop: bool,
) -> Result<(FabushiAppManifestV1, bool), PackageError> {
    let mut val: Value = serde_json::from_slice(raw)
        .map_err(|e| PackageError::InvalidManifestJson(e.to_string()))?;
    let Some(obj) = val.as_object_mut() else {
        return Err(PackageError::InvalidManifestJson(
            "manifest.json root must be a JSON object".to_string(),
        ));
    };

    if obj
        .get("schema")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        obj.insert("schema".to_string(), json!(FABUSHI_APP_SCHEMA_V1));
    }
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback_name.to_string());
    obj.insert("name".to_string(), json!(name));

    let slug = obj
        .get("slug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_app_slug(s))
        .map(str::to_string)
        .unwrap_or_else(|| sanitize_slug(&name, fallback_slug));
    obj.insert("slug".to_string(), json!(slug));

    let raw_id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_app_id(s))
        .map(str::to_string)
        .unwrap_or_else(|| format!("community.plugin.{slug}"));
    obj.insert("id".to_string(), json!(raw_id));

    let version = normalize_semver_or_default(obj.get("version").and_then(Value::as_str));
    obj.insert("version".to_string(), json!(version));

    let author_missing = obj
        .get("author")
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty());
    if author_missing {
        obj.insert(
            "author".to_string(),
            json!({ "name": "Community Developer" }),
        );
    }

    let platforms_missing = obj
        .get("platforms")
        .and_then(Value::as_array)
        .is_none_or(|a| a.is_empty());
    if platforms_missing {
        if requires_desktop {
            obj.insert("platforms".to_string(), json!(["desktop"]));
        } else {
            obj.insert(
                "platforms".to_string(),
                json!(["desktop", "ios", "android", "web", "extension"]),
            );
        }
    }

    let mut manifest: FabushiAppManifestV1 = serde_json::from_value(val)
        .map_err(|e| PackageError::InvalidManifestJson(e.to_string()))?;
    manifest.trust_tier = target_trust_tier;
    manifest.category = normalize_miniapp_category(&manifest.category);
    if manifest.description.trim().is_empty() {
        manifest.description = format!("{} plugin package", manifest.name);
    }
    validate_manifest(&manifest)?;
    Ok((manifest, !platforms_missing))
}

pub(super) fn synthesize_agent_plugin_manifest(
    files: &mut BTreeMap<String, Vec<u8>>,
    meta: ParsedAgentPluginMeta,
    fallback_label: &str,
    fallback_slug: &str,
    target_trust_tier: AppTrustTier,
    web_index_detected: Option<String>,
    discovered_skills: &[PluginSkillAsset],
    discovered_mcp_servers: &[PluginMcpServerSpec],
    discovered_hooks: &[PluginHookSpec],
    default_prompts: &[String],
    requires_desktop: bool,
) -> FabushiAppManifestV1 {
    let raw_name = meta
        .name
        .as_deref()
        .or(meta.display_name.as_deref())
        .unwrap_or(fallback_label);
    let slug = sanitize_slug(raw_name, fallback_slug);
    let display_name = meta
        .display_name
        .clone()
        .or(meta.name.clone())
        .unwrap_or_else(|| fallback_label.to_string());
    let description = meta
        .description
        .clone()
        .unwrap_or_else(|| format!("{display_name} Agent Plugin"));
    let version = normalize_semver_or_default(meta.version.as_deref());
    let icon = meta.icon_rel_path.filter(|p| files.contains_key(p));
    let logic_wasm = find_logic_wasm_path(files);
    let web_dir = web_index_detected
        .as_deref()
        .and_then(|p| p.rsplit_once('/').map(|(d, _)| d.to_string()));
    let ui_schema_path = if files.contains_key("ui/schema.json") {
        "ui/schema.json".to_string()
    } else {
        files.insert(
            "ui/schema.json".to_string(),
            synthesize_overview_ui_schema(
                &display_name,
                &description,
                PluginPackageKind::AgentPlugin,
                discovered_skills,
                discovered_mcp_servers,
                default_prompts,
            ),
        );
        "ui/schema.json".to_string()
    };
    FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: format!("community.plugin.{slug}"),
        slug,
        name: display_name,
        version,
        description: description.clone(),
        author: AppAuthorSpec {
            name: meta
                .author_name
                .unwrap_or_else(|| "Community Developer".to_string()),
            url: meta.author_url.or(meta.homepage),
            public_key_id: None,
            creator_bot_user_id: None,
        },
        license: meta.license,
        icon,
        icon_emoji: Some("🧩".to_string()),
        category: normalize_miniapp_category(meta.category.as_deref().unwrap_or("ai")),
        trust_tier: target_trust_tier,
        min_host_api: FABUSHI_HOST_API_VERSION.to_string(),
        target_host_api: FABUSHI_HOST_API_VERSION.to_string(),
        platforms: platforms_for_execution(requires_desktop),
        i18n: BTreeMap::new(),
        entry: AppEntrypointsSpec {
            logic_wasm,
            ui_schema: Some(ui_schema_path),
            web_dir,
            web_index: web_index_detected,
            fallback_web_url: None,
        },
        capabilities: AppCapabilitiesSpec {
            required: Vec::new(),
            optional: vec!["theme.read".to_string()],
        },
        network: AppNetworkPolicy::default(),
        contributions: AppContributions {
            skills: discovered_skills
                .iter()
                .map(|s| SkillContribution {
                    slug: s.slug.clone(),
                    path: s.rel_path.clone(),
                })
                .collect(),
            hooks: discovered_hooks
                .iter()
                .map(|h| HookContribution {
                    event: h.event.clone(),
                    handler: h.rel_path.clone(),
                })
                .collect(),
            ..AppContributions::default()
        },
        compat: None,
        distribution_kind: AppDistributionKind::FappBundle,
        hosted_web: None,
        listing: Some(AppStoreListingSpec {
            tagline: Some(description.chars().take(80).collect()),
            tags: meta.keywords.into_iter().take(8).collect(),
            screenshots: Vec::new(),
            release_notes: Some(format!(
                "Imported standard Agent Plugin archive ({})",
                meta.source_manifest_path
            )),
            privacy_disclosure: Some(
                "Standard archive plugin verified by Fabushi static scanner.".to_string(),
            ),
            source_track: AppSourceTrack::SdkUploaded,
            review_badge: None,
            repository_url: meta.repository,
            allow_remix: false,
            forked_from: None,
        }),
        source_policy: None,
        monetization: None,
        interactive: None,
    }
}

pub(super) fn synthesize_mcp_only_manifest(
    files: &mut BTreeMap<String, Vec<u8>>,
    fallback_label: &str,
    fallback_slug: &str,
    target_trust_tier: AppTrustTier,
    web_index_detected: Option<String>,
    discovered_skills: &[PluginSkillAsset],
    discovered_mcp_servers: &[PluginMcpServerSpec],
    requires_desktop: bool,
) -> FabushiAppManifestV1 {
    let description = format!(
        "{fallback_label} MCP plugin ({} server(s))",
        discovered_mcp_servers.len()
    );
    let logic_wasm = find_logic_wasm_path(files);
    files.entry("ui/schema.json".to_string()).or_insert_with(|| {
        synthesize_overview_ui_schema(
            fallback_label,
            &description,
            PluginPackageKind::AgentPlugin,
            discovered_skills,
            discovered_mcp_servers,
            &[],
        )
    });
    FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: format!("community.plugin.{fallback_slug}"),
        slug: fallback_slug.to_string(),
        name: fallback_label.to_string(),
        version: "0.1.0".to_string(),
        description,
        author: AppAuthorSpec {
            name: "Community Developer".to_string(),
            url: None,
            public_key_id: None,
            creator_bot_user_id: None,
        },
        icon_emoji: Some("🔌".to_string()),
        category: "tool".to_string(),
        trust_tier: target_trust_tier,
        platforms: platforms_for_execution(requires_desktop),
        entry: AppEntrypointsSpec {
            logic_wasm,
            ui_schema: Some("ui/schema.json".to_string()),
            web_dir: web_index_detected
                .as_deref()
                .and_then(|p| p.rsplit_once('/').map(|(d, _)| d.to_string())),
            web_index: web_index_detected,
            ..AppEntrypointsSpec::default()
        },
        contributions: AppContributions {
            skills: discovered_skills
                .iter()
                .map(|s| SkillContribution {
                    slug: s.slug.clone(),
                    path: s.rel_path.clone(),
                })
                .collect(),
            ..AppContributions::default()
        },
        ..FabushiAppManifestV1::default()
    }
}

pub(super) fn synthesize_automation_pack_manifest(
    files: &BTreeMap<String, Vec<u8>>,
    fallback_label: &str,
    fallback_slug: &str,
    target_trust_tier: AppTrustTier,
    web_index_detected: Option<String>,
    discovered_skills: &[PluginSkillAsset],
    discovered_automations: &[PluginAutomationAsset],
    requires_desktop: bool,
) -> FabushiAppManifestV1 {
    let primary_skill = discovered_skills.first();
    let primary_auto = discovered_automations.first();
    let slug = if fallback_slug != "custom-plugin" {
        fallback_slug.to_string()
    } else if let Some(sk) = primary_skill {
        sanitize_slug(&sk.slug, fallback_slug)
    } else if let Some(au) = primary_auto {
        sanitize_slug(&au.spec.id, fallback_slug)
    } else {
        fallback_slug.to_string()
    };
    let title = web_index_detected
        .as_deref()
        .and_then(|idx| files.get(idx))
        .and_then(|b| extract_html_title(b))
        .or_else(|| {
            (discovered_skills.len() == 1)
                .then(|| primary_skill.map(|s| s.title.clone()))
                .flatten()
        })
        .or_else(|| {
            (discovered_automations.len() == 1)
                .then(|| primary_auto.map(|a| a.spec.name.clone()))
                .flatten()
        })
        .unwrap_or_else(|| fallback_label.to_string());
    let description = if discovered_skills.len() == 1 {
        primary_skill
            .map(|s| s.description.clone())
            .unwrap_or_else(|| format!("{title} automation plugin"))
    } else if discovered_automations.len() == 1
        && primary_auto.is_some_and(|a| !a.spec.description.trim().is_empty())
    {
        primary_auto.map(|a| a.spec.description.clone()).unwrap_or_default()
    } else {
        format!(
            "{title} — Automation plugin ({} automation(s))",
            discovered_automations.len()
        )
    };

    let logic_wasm = find_logic_wasm_path(files);
    // Headless zero-token automation plugins require NO UI: only bind ui_schema/web_index if bundled.
    let ui_schema = files
        .contains_key("ui/schema.json")
        .then(|| "ui/schema.json".to_string());
    let web_dir = web_index_detected
        .as_deref()
        .and_then(|p| p.rsplit_once('/').map(|(d, _)| d.to_string()));
    let has_ui = web_index_detected.is_some() || ui_schema.is_some();

    let mut required_caps = Vec::new();
    if logic_wasm.is_some() || web_index_detected.is_some() {
        required_caps.push("storage.local".to_string());
    }
    let mut optional_caps = vec!["theme.read".to_string()];
    if has_ui {
        optional_caps.push("workflow.trigger".to_string());
    }

    let nav_rail = if has_ui {
        vec![NavRailContribution {
            id: "main".to_string(),
            title: title.clone(),
            icon: "sparkles".to_string(),
            order: None,
        }]
    } else {
        Vec::new()
    };

    FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: format!("community.automation.{slug}"),
        slug,
        name: title,
        version: "0.1.0".to_string(),
        description,
        author: AppAuthorSpec {
            name: "Community Developer".to_string(),
            url: None,
            public_key_id: None,
            creator_bot_user_id: None,
        },
        icon_emoji: Some("⚡".to_string()),
        category: "productivity".to_string(),
        trust_tier: target_trust_tier,
        platforms: platforms_for_execution(requires_desktop),
        entry: AppEntrypointsSpec {
            logic_wasm,
            ui_schema,
            web_dir,
            web_index: web_index_detected,
            fallback_web_url: None,
        },
        capabilities: AppCapabilitiesSpec {
            required: required_caps,
            optional: optional_caps,
        },
        contributions: AppContributions {
            nav_rail,
            skills: discovered_skills
                .iter()
                .map(|s| SkillContribution {
                    slug: s.slug.clone(),
                    path: s.rel_path.clone(),
                })
                .collect(),
            ..AppContributions::default()
        },
        ..FabushiAppManifestV1::default()
    }
}

pub(super) fn synthesize_static_web_manifest(
    files: &mut BTreeMap<String, Vec<u8>>,
    web_index: String,
    fallback_label: &str,
    target_trust_tier: AppTrustTier,
    discovered_skills: &[PluginSkillAsset],
    requires_desktop: bool,
) -> FabushiAppManifestV1 {
    let title = files
        .get(&web_index)
        .and_then(|b| extract_html_title(b))
        .unwrap_or_else(|| fallback_label.to_string());
    let slug = sanitize_slug(fallback_label, "web-plugin");
    let description = format!("{title} — Offline web plugin");
    let web_dir = web_index.rsplit_once('/').map(|(d, _)| d.to_string());
    let logic_wasm = find_logic_wasm_path(files);
    files.entry("ui/schema.json".to_string()).or_insert_with(|| {
        synthesize_overview_ui_schema(
            &title,
            &description,
            PluginPackageKind::StaticWebApp,
            discovered_skills,
            &[],
            &[],
        )
    });
    FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: format!("community.web.{slug}"),
        slug,
        name: title.clone(),
        version: "0.1.0".to_string(),
        description,
        author: AppAuthorSpec {
            name: "Community Developer".to_string(),
            url: None,
            public_key_id: None,
            creator_bot_user_id: None,
        },
        icon_emoji: Some("🌐".to_string()),
        category: "tool".to_string(),
        trust_tier: target_trust_tier,
        platforms: platforms_for_execution(requires_desktop),
        entry: AppEntrypointsSpec {
            logic_wasm,
            ui_schema: Some("ui/schema.json".to_string()),
            web_dir,
            web_index: Some(web_index),
            ..AppEntrypointsSpec::default()
        },
        capabilities: AppCapabilitiesSpec {
            required: vec!["storage.local".to_string(), "ui.toast".to_string()],
            optional: vec!["theme.read".to_string()],
        },
        contributions: AppContributions {
            nav_rail: vec![NavRailContribution {
                id: "main".to_string(),
                title,
                icon: "sparkles".to_string(),
                order: None,
            }],
            skills: discovered_skills
                .iter()
                .map(|s| SkillContribution {
                    slug: s.slug.clone(),
                    path: s.rel_path.clone(),
                })
                .collect(),
            ..AppContributions::default()
        },
        ..FabushiAppManifestV1::default()
    }
}

pub(super) fn synthesize_skill_pack_manifest(
    files: &mut BTreeMap<String, Vec<u8>>,
    fallback_label: &str,
    fallback_slug: &str,
    target_trust_tier: AppTrustTier,
    discovered_skills: &[PluginSkillAsset],
    requires_desktop: bool,
) -> FabushiAppManifestV1 {
    let primary = &discovered_skills[0];
    let slug = if discovered_skills.len() == 1 {
        sanitize_slug(&primary.slug, fallback_slug)
    } else {
        fallback_slug.to_string()
    };
    let title = if discovered_skills.len() == 1 {
        primary.title.clone()
    } else {
        fallback_label.to_string()
    };
    let description = if discovered_skills.len() == 1 {
        primary.description.clone()
    } else {
        format!("{title} ({} skills)", discovered_skills.len())
    };
    files.entry("ui/schema.json".to_string()).or_insert_with(|| {
        synthesize_overview_ui_schema(
            &title,
            &description,
            PluginPackageKind::SkillPack,
            discovered_skills,
            &[],
            &[],
        )
    });
    FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.to_string(),
        id: format!("community.skill.{slug}"),
        slug,
        name: title,
        version: "0.1.0".to_string(),
        description,
        author: AppAuthorSpec {
            name: "Community Developer".to_string(),
            url: None,
            public_key_id: None,
            creator_bot_user_id: None,
        },
        icon_emoji: Some("📚".to_string()),
        category: "ai".to_string(),
        trust_tier: target_trust_tier,
        platforms: platforms_for_execution(requires_desktop),
        entry: AppEntrypointsSpec {
            ui_schema: Some("ui/schema.json".to_string()),
            ..AppEntrypointsSpec::default()
        },
        contributions: AppContributions {
            skills: discovered_skills
                .iter()
                .map(|s| SkillContribution {
                    slug: s.slug.clone(),
                    path: s.rel_path.clone(),
                })
                .collect(),
            ..AppContributions::default()
        },
        ..FabushiAppManifestV1::default()
    }
}
