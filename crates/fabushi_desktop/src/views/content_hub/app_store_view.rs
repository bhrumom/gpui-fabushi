//! App Store helper functions, sub-tab normalization, category labels, and catalog badge
//! predicates shared by `codex_plugins_view`, `fapp_host`, and `app_shell`.

use fabushi_harness::apps::{HostedInstalledAppRecord, SemVer};
use fabushi_proto::creations::AppStoreMiniAppEntry;
use fabushi_proto::miniapp_package_contracts::{
    AppCatalogItemDto, AppDistributionKind, AppForkSourceSpec,
    miniapp_category_display_label, normalize_miniapp_category,
};

use crate::i18n::tr_str;
use crate::views::content_hub::ContentHubWorkspace;

pub const APPSTORE_ACCENT: u32 = 0x3A3A3E;

/// Primary MiniApp category filter slugs surfaced directly as quick filter pills inside MiniApps.
pub const MINIAPP_QUICK_CATEGORY_FILTERS: &[&str] = &[
    "game",
    "tool",
    "productivity",
    "ai",
    "entertainment",
    "education",
    "developer",
];

/// Canonical macOS App Store sub-navigation tabs.
pub const APPSTORE_SUB_TABS: &[(&str, &str, &str)] = &[
    ("today", "探索", "Discover"),
    ("create", "创作", "Create"),
    ("work", "工作", "Work"),
    ("play", "娱乐", "Play"),
    ("develop", "开发", "Develop"),
    ("categories", "类别", "Categories"),
    ("installed", "常用", "My Apps"),
];

pub fn normalize_appstore_sub_tab(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "today" | "discover" | "featured" => "today",
        "create" | "creativity" => "create",
        "work" | "productivity" => "work",
        "play" | "entertainment" => "play",
        "develop" | "developer" => "develop",
        "categories" | "browse" => "categories",
        "installed" | "saved" | "my_apps" | "favorites" | "updates" | "library" => "installed",
        _ => "today",
    }
}

/// Sanitizes a bot username handle, stripping leading `@` and whitespace and rejecting empty,
/// dot-only (e.g. `.`, `..`), or otherwise malformed slugs so UI never displays `@.` or `@`.
pub fn sanitize_miniapp_bot_username(raw: &str) -> Option<&str> {
    let clean = raw.trim().trim_start_matches('@').trim();
    if clean.is_empty()
        || clean.starts_with('.')
        || clean.ends_with('.')
        || !clean.chars().any(|c| c.is_ascii_alphanumeric())
        || clean
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return None;
    }
    Some(clean)
}

/// Extracts a clean display host (e.g. `sarvakosa.com`) from a public HTTP(S) web URL.
pub fn extract_web_url_host(web_url: &str) -> Option<String> {
    let origin = browser_policy::destination_origin(web_url.trim())?;
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or(&origin);
    let host = if authority.starts_with('[') {
        authority
    } else {
        authority.split(':').next().unwrap_or(authority)
    }
    .trim();
    (!host.is_empty()).then(|| host.to_string())
}

/// Formats an online Mini App card subtitle cleanly:
/// - With a valid bot handle: `@handle · description` (or `@handle` if description is empty)
/// - Without a bot handle (standalone Web App): `host · description` (or `host` / `description`)
/// Never renders broken `@.` or `@ · ...` strings.
pub fn format_miniapp_subtitle(bot_username: &str, web_url: &str, description: &str) -> String {
    let desc = description.trim();
    if let Some(handle) = sanitize_miniapp_bot_username(bot_username) {
        if desc.is_empty() {
            format!("@{handle}")
        } else {
            format!("@{handle} · {desc}")
        }
    } else if let Some(host) = extract_web_url_host(web_url) {
        if desc.is_empty() {
            host
        } else {
            format!("{host} · {desc}")
        }
    } else {
        desc.to_string()
    }
}

/// Returns `true` when an online `AppStoreMiniAppEntry` duplicates a local `HostedInstalledAppRecord`
/// (e.g., locally-projected botless `hostedUrl` entries that already appear under Personal Web Shortcuts).
pub fn miniapp_entry_matches_hosted_record(
    entry: &AppStoreMiniAppEntry,
    rec: &HostedInstalledAppRecord,
) -> bool {
    let entry_origin = browser_policy::destination_origin(entry.web_url.trim());
    let rec_origin = browser_policy::destination_origin(rec.canonical_origin.trim())
        .or_else(|| browser_policy::destination_origin(rec.launch_url.trim()));
    let origin_matches = matches!(
        (entry_origin.as_deref(), rec_origin.as_deref()),
        (Some(eo), Some(ro)) if eo.eq_ignore_ascii_case(ro)
    );
    if sanitize_miniapp_bot_username(&entry.bot_username).is_none() {
        return origin_matches
            || (!entry.short_name.trim().is_empty()
                && (entry.short_name.trim().eq_ignore_ascii_case(rec.slug.trim())
                    || entry.short_name.trim().eq_ignore_ascii_case(rec.app_id.trim())))
            || (!entry.title.trim().is_empty()
                && entry.title.trim().eq_ignore_ascii_case(rec.name.trim()));
    }
    false
}

pub fn deduplicated_online_miniapp_count(ws: &ContentHubWorkspace) -> usize {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for rec in &ws.installed_hosted_records {
        let key = browser_policy::destination_origin(rec.canonical_origin.trim())
            .or_else(|| browser_policy::destination_origin(rec.launch_url.trim()))
            .map(|o| format!("origin:{}", o.to_ascii_lowercase()))
            .unwrap_or_else(|| format!("id:{}", rec.app_id.trim().to_ascii_lowercase()));
        seen.insert(key);
    }
    for item in &ws.remote_fapp_catalog {
        if item.distribution_kind != AppDistributionKind::HostedUrl {
            continue;
        }
        let key = item
            .hosted_web
            .as_ref()
            .and_then(|hw| {
                browser_policy::destination_origin(hw.canonical_origin.trim())
                    .or_else(|| browser_policy::destination_origin(hw.launch_url.trim()))
            })
            .map(|o| format!("origin:{}", o.to_ascii_lowercase()))
            .unwrap_or_else(|| format!("id:{}", item.id.trim().to_ascii_lowercase()));
        seen.insert(key);
    }
    for m in &ws.installed_miniapps {
        if crate::components::bots::fapp_host::is_fabushi_app_uri(&m.web_url) {
            continue;
        }
        if ws
            .installed_hosted_records
            .iter()
            .any(|rec| miniapp_entry_matches_hosted_record(m, rec))
        {
            continue;
        }
        let key = if let Some(un) = sanitize_miniapp_bot_username(&m.bot_username) {
            format!(
                "bot:{}:{}",
                un.to_ascii_lowercase(),
                m.short_name.trim().to_ascii_lowercase()
            )
        } else if let Some(orig) = browser_policy::destination_origin(m.web_url.trim()) {
            format!("origin:{}", orig.to_ascii_lowercase())
        } else {
            format!("short:{}", m.short_name.trim().to_ascii_lowercase())
        };
        seen.insert(key);
    }
    seen.len()
}

/// Returns a localized display label for a MiniApp category slug or alias
/// (e.g. `"game"` -> `"游戏"` / `"Games"`, `"tool"` -> `"工具"` / `"Tools"`).
pub fn localized_miniapp_category_label(raw: &str, lang: &str) -> &'static str {
    if lang.starts_with("zh") {
        return miniapp_category_display_label(raw);
    }
    match normalize_miniapp_category(raw).as_str() {
        "game" => "Games",
        "tool" => "Tools",
        "productivity" => "Productivity",
        "ai" => "AI Assistants",
        "entertainment" => "Entertainment",
        "education" => "Education",
        "reference" => "Reference",
        "social" => "Social",
        "finance" => "Finance",
        "commerce" => "Commerce",
        "lifestyle" => "Lifestyle",
        "developer" => "Developer",
        _ => "Apps",
    }
}

/// Returns `true` when `item` (respecting the `stable` channel pointer `item.version`) has a
/// strictly newer SemVer release than `installed_version`.
pub fn is_catalog_upgrade_available(
    item: &AppCatalogItemDto,
    installed_version: Option<&str>,
) -> bool {
    if item.distribution_kind != AppDistributionKind::FappBundle {
        return false;
    }
    if item
        .active_channel
        .as_deref()
        .is_some_and(|ch| ch.trim().eq_ignore_ascii_case("beta"))
    {
        return false;
    }
    let Some(inst) = installed_version.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let catalog_ver = item.version.trim();
    match (SemVer::parse(catalog_ver), SemVer::parse(inst)) {
        (Some(cat), Some(cur)) => cat > cur,
        _ => false,
    }
}

/// Returns `true` when `item`'s active `stable` channel pointer was rolled back to a lower
/// SemVer than the user's currently installed version.
pub fn is_catalog_channel_rolled_back(
    item: &AppCatalogItemDto,
    installed_version: Option<&str>,
) -> bool {
    if item.distribution_kind != AppDistributionKind::FappBundle {
        return false;
    }
    let Some(inst) = installed_version.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let catalog_ver = item.version.trim();
    match (SemVer::parse(catalog_ver), SemVer::parse(inst)) {
        (Some(cat), Some(cur)) => cat < cur,
        _ => false,
    }
}

/// Resolves the trimmed non-empty release notes for a store catalog item.
pub fn catalog_item_release_notes(item: &AppCatalogItemDto) -> Option<&str> {
    item.release_notes
        .as_deref()
        .or_else(|| item.listing.as_ref().and_then(|l| l.release_notes.as_deref()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Resolves the trimmed non-empty public GitHub/source repository URL for a store catalog item.
pub fn catalog_item_repository_url(item: &AppCatalogItemDto) -> Option<&str> {
    item.repository_url
        .as_deref()
        .or_else(|| {
            item.listing
                .as_ref()
                .and_then(|l| l.repository_url.as_deref())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Resolves upstream remix/fork attribution metadata for a store catalog item, if present.
pub fn catalog_item_forked_from(item: &AppCatalogItemDto) -> Option<&AppForkSourceSpec> {
    item.forked_from
        .as_ref()
        .or_else(|| item.listing.as_ref().and_then(|l| l.forked_from.as_ref()))
}

/// Returns `true` when the author enabled community Remix/Fork for this store MiniApp.
pub fn catalog_item_allows_remix(item: &AppCatalogItemDto) -> bool {
    if let Some(sp) = item
        .source_policy
        .as_ref()
        .or_else(|| item.manifest.as_ref().and_then(|m| m.source_policy.as_ref()))
    {
        if !sp.allow_ai_derive {
            return false;
        }
    }
    item.allow_remix || item.listing.as_ref().is_some_and(|l| l.allow_remix)
}

/// Returns a human-readable source-protection badge (`(label, is_protected)`) for `.fapp` store items.
pub fn catalog_item_source_policy_badge(
    item: &AppCatalogItemDto,
    lang: &str,
) -> Option<(&'static str, bool)> {
    if item.distribution_kind != AppDistributionKind::FappBundle {
        return None;
    }
    let sp = item
        .source_policy
        .as_ref()
        .or_else(|| item.manifest.as_ref().and_then(|m| m.source_policy.as_ref()));
    match sp {
        Some(policy) => match policy.visibility {
            fabushi_proto::miniapp_package_contracts::AppSourceVisibility::Closed => {
                Some((tr_str(lang, "闭源受保护", "Source Protected"), true))
            }
            fabushi_proto::miniapp_package_contracts::AppSourceVisibility::InspectOnly => {
                Some((tr_str(lang, "源码只读", "Inspect Only"), false))
            }
            fabushi_proto::miniapp_package_contracts::AppSourceVisibility::Open => None,
        },
        None if !catalog_item_allows_remix(item) => {
            Some((tr_str(lang, "闭源受保护", "Source Protected"), true))
        }
        None => None,
    }
}

/// Returns a concise monetization/pricing badge label for paid, subscription, or freemium apps.
pub fn catalog_item_pricing_badge(item: &AppCatalogItemDto, lang: &str) -> Option<&'static str> {
    let mon = item
        .monetization
        .as_ref()
        .or_else(|| item.manifest.as_ref().and_then(|m| m.monetization.as_ref()))?;
    match mon.pricing_model {
        fabushi_proto::miniapp_package_contracts::AppPricingModel::Free => None,
        fabushi_proto::miniapp_package_contracts::AppPricingModel::OneTime => {
            Some(tr_str(lang, "付费买断", "Paid"))
        }
        fabushi_proto::miniapp_package_contracts::AppPricingModel::Subscription => {
            Some(tr_str(lang, "订阅制", "Subscription"))
        }
        fabushi_proto::miniapp_package_contracts::AppPricingModel::Freemium => {
            Some(tr_str(lang, "含内购", "Freemium"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::TdesktopThemePalette;
    use fabushi_harness::apps::{
        FabushiAppManifestV1, HostedWebBridgeMode, HostedWebOwnershipMode, InstalledAppStatus,
    };

    #[std::prelude::v1::test]
    fn sanitize_bot_username_rejects_empty_and_dot_handles() {
        assert_eq!(sanitize_miniapp_bot_username(""), None);
        assert_eq!(sanitize_miniapp_bot_username("   "), None);
        assert_eq!(sanitize_miniapp_bot_username("."), None);
        assert_eq!(sanitize_miniapp_bot_username(".."), None);
        assert_eq!(sanitize_miniapp_bot_username("@."), None);
        assert_eq!(sanitize_miniapp_bot_username(" @.. "), None);
        assert_eq!(sanitize_miniapp_bot_username("bad/handle"), None);
        assert_eq!(
            sanitize_miniapp_bot_username("@fabushi_bot"),
            Some("fabushi_bot")
        );
        assert_eq!(
            sanitize_miniapp_bot_username("  fabushi_bot  "),
            Some("fabushi_bot")
        );
    }

    #[std::prelude::v1::test]
    fn format_miniapp_subtitle_never_renders_broken_at_dot() {
        assert_eq!(
            format_miniapp_subtitle(
                "",
                "https://sarvakosa.com/",
                "梵文陀罗尼资料库"
            ),
            "sarvakosa.com · 梵文陀罗尼资料库"
        );
        assert_eq!(
            format_miniapp_subtitle(
                ".",
                "https://sarvakosa.com/dict",
                "梵文陀罗尼资料库"
            ),
            "sarvakosa.com · 梵文陀罗尼资料库"
        );
        assert_eq!(
            format_miniapp_subtitle("@fabushi_bot", "https://connect.ombhrum.com", "全球法布施"),
            "@fabushi_bot · 全球法布施"
        );
        assert_eq!(
            format_miniapp_subtitle("", "", "纯描述"),
            "纯描述"
        );
    }

    #[std::prelude::v1::test]
    fn appstore_sub_tabs_use_my_apps_instead_of_installed() {
        let saved_tab = APPSTORE_SUB_TABS
            .iter()
            .find(|&&(slug, _, _)| slug == "installed")
            .expect("saved tab present");
        assert_eq!(saved_tab.1, "常用");
        assert_eq!(saved_tab.2, "My Apps");
        assert_eq!(normalize_appstore_sub_tab("saved"), "installed");
        assert_eq!(normalize_appstore_sub_tab("my_apps"), "installed");
        assert_eq!(normalize_appstore_sub_tab("installed"), "installed");
    }

    #[std::prelude::v1::test]
    fn deduplicated_online_miniapp_count_eliminates_hosted_duplicates() {
        let mut ws = ContentHubWorkspace::new(TdesktopThemePalette::default(), "zh-CN");
        let hosted = HostedInstalledAppRecord {
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            slug: "sarvakosa".to_string(),
            name: "梵音宝典".to_string(),
            version: "1.0.0".to_string(),
            launch_url: "https://sarvakosa.com/".to_string(),
            canonical_origin: "https://sarvakosa.com".to_string(),
            allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
            ownership_mode: HostedWebOwnershipMode::ThirdPartyDirectory,
            bridge_injection: HostedWebBridgeMode::None,
            attribution_text: "第三方网站 · sarvakosa.com".to_string(),
            manifest: FabushiAppManifestV1::default(),
            status: InstalledAppStatus::Active,
            installed_at_ms: 1,
            updated_at_ms: 1,
            pinned_nav_rail: false,
        };
        let projected_dup = AppStoreMiniAppEntry {
            bot_user_id: 1,
            bot_username: String::new(),
            short_name: "sarvakosa".to_string(),
            title: "梵音宝典".to_string(),
            description: "梵文陀罗尼资料库".to_string(),
            web_url: "https://sarvakosa.com/".to_string(),
            icon_url: None,
            deep_link: "fabushi://apps/sarvakosa".to_string(),
        };
        let bot_online = AppStoreMiniAppEntry {
            bot_user_id: 2,
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            title: "全球法布施 / 禅房".to_string(),
            description: "全球法布施共修".to_string(),
            web_url: "https://connect.ombhrum.com/miniapps/fabushi".to_string(),
            icon_url: None,
            deep_link: "tg://miniapp/fabushi_bot/fabushi".to_string(),
        };
        let remote_hosted: AppCatalogItemDto = serde_json::from_value(serde_json::json!({
            "id": "web.thirdparty.com.sarvakosa",
            "slug": "sarvakosa",
            "name": "梵音宝典",
            "version": "1.0.0",
            "sha256": "",
            "downloadUrl": "",
            "distributionKind": "hostedUrl",
            "hostedWeb": {
                "launchUrl": "https://sarvakosa.com/",
                "canonicalOrigin": "https://sarvakosa.com"
            }
        }))
        .expect("deserialize AppCatalogItemDto");

        assert!(miniapp_entry_matches_hosted_record(&projected_dup, &hosted));
        assert!(!miniapp_entry_matches_hosted_record(&bot_online, &hosted));

        ws.installed_hosted_records.push(hosted);
        ws.remote_fapp_catalog.push(remote_hosted);
        ws.installed_miniapps.push(projected_dup);
        ws.installed_miniapps.push(bot_online);

        assert_eq!(deduplicated_online_miniapp_count(&ws), 2);
    }
}

