//! Zero-network parsers for native `fabushi.site/v1` manifests, JSON Feed 1.1 (`_fabushi`
//! extensions), and external MiniApp / Game / 3D Scene Swipe Feed conversion.

use std::collections::BTreeMap;

use serde_json::Value;
use url::Url;

use super::parsers_web::{
    deterministic_site_bot_id, extract_origin_and_domain, parse_timestamp_ms, resolve_public_url,
    sanitize_federated_slug, strip_html_tags, truncate_chars,
};
use super::types::{
    FederatedActionButton, FederatedBotIdentity, FederatedCommerceMeta, FederatedEcosystemApp,
    FederatedFeedChannel, FederatedFeedItem, FederatedFetchPolicy, FederatedItemKind,
    FederatedMediaMeta, FederatedSkillEndpoint, FederatedSkillSpec, FederationError,
    MAX_APPS_PER_FEDERATED_SITE, MAX_SKILLS_PER_FEDERATED_SITE,
};

/// Parsed structure from native `/.well-known/fabushi.json` (or `fabushi-feed.json`).
#[derive(Debug, Clone)]
pub struct ParsedNativeSiteManifest {
    pub bot: FederatedBotIdentity,
    pub skills: Vec<FederatedSkillSpec>,
    pub apps: Vec<FederatedEcosystemApp>,
    pub channels: Vec<FederatedFeedChannel>,
    pub fetch_policy: FederatedFetchPolicy,
}

/// Parses a native `fabushi.site/v1` (or `fabushi-open-feed/1.0`) JSON manifest.
pub fn parse_native_site_manifest(
    origin_url: &Url,
    source_url: &str,
    raw_bytes: &[u8],
) -> Result<ParsedNativeSiteManifest, FederationError> {
    let val: Value = serde_json::from_slice(raw_bytes).map_err(|e| FederationError::Parse {
        source_url: source_url.to_string(),
        reason: e.to_string(),
    })?;
    let (origin, domain) = extract_origin_and_domain(origin_url)?;

    let bot_obj = val
        .get("bot")
        .or_else(|| val.get("source"))
        .and_then(Value::as_object)
        .ok_or_else(|| FederationError::Parse {
            source_url: source_url.to_string(),
            reason: "manifest missing `bot` or `source` object".to_string(),
        })?;

    let display_name = opt_str_obj(bot_obj, &["display_name", "displayName", "name"])
        .unwrap_or_else(|| domain.clone());
    let bot_id = deterministic_site_bot_id(&domain);
    let handle = opt_str_obj(bot_obj, &["handle"]).unwrap_or_else(|| format!("@{domain}"));
    let description = opt_str_obj(bot_obj, &["description", "bio"]).unwrap_or_default();
    let avatar_url = opt_str_obj(bot_obj, &["avatar_url", "avatarUrl", "icon"])
        .and_then(|u| resolve_public_url(origin_url, &u));
    let homepage_url = opt_str_obj(bot_obj, &["homepage_url", "homepageUrl", "homepage"])
        .and_then(|u| resolve_public_url(origin_url, &u))
        .unwrap_or_else(|| origin.clone());
    let categories = string_array(bot_obj.get("categories").or_else(|| bot_obj.get("category")));
    let languages = string_array(bot_obj.get("languages").or_else(|| bot_obj.get("lang")));
    let soul_md = opt_str_obj(bot_obj, &["soul_md", "soulMd"]).unwrap_or_else(|| {
        format!("# {display_name}\n\nFederated Fabushi Site Bot for `{domain}`.\n\n{description}\n")
    });

    let bot = FederatedBotIdentity {
        bot_id,
        domain: domain.clone(),
        origin: origin.clone(),
        handle,
        display_name,
        description,
        avatar_url,
        homepage_url,
        soul_md,
        categories,
        languages,
        verified_manifest: true,
    };

    let mut skills = Vec::new();
    if let Some(arr) = val.get("skills").and_then(Value::as_array) {
        for (idx, item) in arr.iter().take(MAX_SKILLS_PER_FEDERATED_SITE).enumerate() {
            let Some(obj) = item.as_object() else { continue };
            let name =
                opt_str_obj(obj, &["name", "title"]).unwrap_or_else(|| format!("Skill {idx}"));
            let raw_slug = opt_str_obj(obj, &["slug", "id"]).unwrap_or_else(|| name.clone());
            let slug = sanitize_federated_slug(&raw_slug, &format!("{}-skill-{idx}", bot.domain));
            let endpoint = obj.get("endpoint").and_then(Value::as_object).and_then(|ep| {
                let raw_url = opt_str_obj(ep, &["url"])?;
                let resolved = resolve_public_url(origin_url, &raw_url)?;
                let method = opt_str_obj(ep, &["method"])
                    .unwrap_or_else(|| "GET".to_string())
                    .to_ascii_uppercase();
                if method != "GET" {
                    return None;
                }
                let mut static_params = BTreeMap::new();
                if let Some(sp) = ep
                    .get("static_params")
                    .or_else(|| ep.get("staticParams"))
                    .and_then(Value::as_object)
                {
                    for (k, v) in sp {
                        if let Some(s) = v.as_str() {
                            static_params.insert(k.clone(), s.to_string());
                        }
                    }
                }
                Some(FederatedSkillEndpoint {
                    method,
                    url: resolved,
                    query_param: opt_str_obj(ep, &["query_param", "queryParam"]),
                    static_params,
                })
            });
            skills.push(FederatedSkillSpec {
                slug,
                name,
                description: opt_str_obj(obj, &["description"]).unwrap_or_default(),
                triggers: string_array(obj.get("triggers")),
                instructions_md: opt_str_obj(
                    obj,
                    &["instructions_md", "instructionsMd", "instructions"],
                )
                .unwrap_or_default(),
                endpoint,
                source_standard: "fabushi.site/v1".to_string(),
            });
        }
    }

    let mut apps = Vec::new();
    if let Some(arr) = val.get("apps").and_then(Value::as_array) {
        for (idx, item) in arr.iter().take(MAX_APPS_PER_FEDERATED_SITE).enumerate() {
            if let Some(app) = parse_ecosystem_app_value(origin_url, &bot, item, idx) {
                apps.push(app);
            }
        }
    }

    let mut channels = Vec::new();
    if let Some(arr) = val
        .get("feeds")
        .or_else(|| val.get("channels"))
        .and_then(Value::as_array)
    {
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else { continue };
            let Some(raw_url) = opt_str_obj(obj, &["url", "feed_url", "feedUrl"]) else {
                continue;
            };
            let Some(url) = resolve_public_url(origin_url, &raw_url) else {
                continue;
            };
            let id = sanitize_federated_slug(
                &opt_str_obj(obj, &["id"]).unwrap_or_else(|| format!("feed-{idx}")),
                &format!("feed-{idx}"),
            );
            let title = opt_str_obj(obj, &["title", "name"]).unwrap_or_else(|| id.clone());
            let format = opt_str_obj(obj, &["format"]).unwrap_or_else(|| {
                if url.ends_with(".xml") {
                    "atom".to_string()
                } else {
                    "json_feed".to_string()
                }
            });
            let default_kind = opt_str_obj(obj, &["default_kind", "default_card_type", "kind"])
                .map(|k| FederatedItemKind::parse_loose(&k))
                .unwrap_or(FederatedItemKind::Knowledge);
            channels.push(FederatedFeedChannel {
                id,
                title,
                url,
                format,
                default_kind,
            });
        }
    }

    let fetch_policy = val
        .get("fetch_policy")
        .and_then(|v| serde_json::from_value::<FederatedFetchPolicy>(v.clone()).ok())
        .unwrap_or_default();

    Ok(ParsedNativeSiteManifest {
        bot,
        skills,
        apps,
        channels,
        fetch_policy,
    })
}

/// Parses JSON Feed 1.1 (`application/feed+json`) including `_fabushi` extensions for
/// independent store products, knowledge/audio cards, MiniApps, and Web/3D Games.
pub fn parse_json_feed_v1_1(
    origin_url: &Url,
    channel_id: &str,
    default_kind: FederatedItemKind,
    bot: &FederatedBotIdentity,
    raw_bytes: &[u8],
    now_ms: i64,
) -> Result<(Vec<FederatedFeedItem>, Vec<FederatedEcosystemApp>), FederationError> {
    let val: Value = serde_json::from_slice(raw_bytes).map_err(|e| FederationError::Parse {
        source_url: origin_url.to_string(),
        reason: e.to_string(),
    })?;
    let Some(raw_items) = val.get("items").and_then(Value::as_array) else {
        return Ok((Vec::new(), Vec::new()));
    };

    let mut items = Vec::new();
    let mut apps = Vec::new();

    for (idx, entry) in raw_items.iter().enumerate() {
        let Some(obj) = entry.as_object() else { continue };
        let title = opt_str_obj(obj, &["title"]).unwrap_or_default();
        let raw_url = opt_str_obj(obj, &["url", "external_url"]);
        let Some(canonical_url) = raw_url.and_then(|u| resolve_public_url(origin_url, &u)) else {
            continue;
        };
        if title.is_empty() {
            continue;
        }
        let raw_id = opt_str_obj(obj, &["id"]).unwrap_or_else(|| format!("{channel_id}-{idx}"));
        let local_slug = sanitize_federated_slug(&raw_id, &format!("item-{idx}"));
        let summary = opt_str_obj(obj, &["summary", "content_text"])
            .or_else(|| opt_str_obj(obj, &["content_html"]).map(|h| strip_html_tags(&h)))
            .unwrap_or_default();
        let cover_url = opt_str_obj(obj, &["image", "banner_image"])
            .and_then(|u| resolve_public_url(origin_url, &u))
            .or_else(|| bot.avatar_url.clone());
        let tags = string_array(obj.get("tags"));
        let published_at_ms = parse_timestamp_ms(
            opt_str_obj(obj, &["date_published", "date_modified"]).as_deref(),
            now_ms,
        );

        let ext = obj.get("_fabushi").and_then(Value::as_object);
        let kind = ext
            .and_then(|e| opt_str_obj(e, &["card_type", "kind"]))
            .map(|k| FederatedItemKind::parse_loose(&k))
            .unwrap_or(default_kind);
        let ttl_sec = ext
            .and_then(|e| e.get("ttl_sec").and_then(Value::as_u64))
            .unwrap_or(3600);

        let mut media = FederatedMediaMeta {
            cover_url,
            stage_url: Some(canonical_url.clone()),
            ..Default::default()
        };
        if let Some(m) = ext.and_then(|e| e.get("media")).and_then(Value::as_object) {
            if let Some(u) =
                opt_str_obj(m, &["audio_url"]).and_then(|u| resolve_public_url(origin_url, &u))
            {
                media.audio_url = Some(u);
            }
            if let Some(u) =
                opt_str_obj(m, &["video_url"]).and_then(|u| resolve_public_url(origin_url, &u))
            {
                media.video_url = Some(u);
            }
            if let Some(u) =
                opt_str_obj(m, &["stage_url"]).and_then(|u| resolve_public_url(origin_url, &u))
            {
                media.stage_url = Some(u);
            }
            if let Some(hint) = opt_str_obj(m, &["controls_hint"]) {
                media.controls_hint = Some(hint);
            }
            media.gallery_urls = string_array(m.get("gallery"))
                .into_iter()
                .filter_map(|u| resolve_public_url(origin_url, &u))
                .collect();
        }
        if let Some(stage) = ext
            .and_then(|e| opt_str_obj(e, &["stage_url"]))
            .and_then(|u| resolve_public_url(origin_url, &u))
        {
            media.stage_url = Some(stage);
        }

        let commerce = ext
            .and_then(|e| e.get("commerce"))
            .and_then(Value::as_object)
            .and_then(|c| {
                let price_cents = c.get("price_cents").and_then(Value::as_i64)?;
                Some(FederatedCommerceMeta {
                    price_cents,
                    original_price_cents: c.get("original_price_cents").and_then(Value::as_i64),
                    currency: opt_str_obj(c, &["currency"]).unwrap_or_else(|| "USD".to_string()),
                    availability: opt_str_obj(c, &["availability"])
                        .unwrap_or_else(|| "https://schema.org/InStock".to_string()),
                    sku: opt_str_obj(c, &["sku"]),
                    verify_url: opt_str_obj(c, &["verify_url"])
                        .and_then(|u| resolve_public_url(origin_url, &u)),
                    checkout_url: opt_str_obj(c, &["checkout_url"])
                        .and_then(|u| resolve_public_url(origin_url, &u)),
                    ucp_profile: opt_str_obj(c, &["ucp_profile"])
                        .and_then(|u| resolve_public_url(origin_url, &u)),
                })
            });

        let app = ext
            .and_then(|e| e.get("app"))
            .and_then(|a| parse_ecosystem_app_value(origin_url, bot, a, idx));
        if let Some(ref parsed_app) = app
            && !apps
                .iter()
                .any(|existing: &FederatedEcosystemApp| existing.app_id == parsed_app.app_id)
        {
            apps.push(parsed_app.clone());
        }

        let mut actions = Vec::new();
        if let Some(raw_actions) = ext.and_then(|e| e.get("actions")).and_then(Value::as_array) {
            for act in raw_actions {
                if let Some(ao) = act.as_object()
                    && let Some(label) = opt_str_obj(ao, &["label"])
                    && let Some(href) = opt_str_obj(ao, &["href"])
                        .and_then(|u| resolve_public_url(origin_url, &u))
                {
                    actions.push(FederatedActionButton {
                        kind: opt_str_obj(ao, &["kind"]).unwrap_or_else(|| "open_url".to_string()),
                        label,
                        href,
                    });
                }
            }
        }
        if actions.is_empty() {
            actions.push(FederatedActionButton {
                kind: "open_url".to_string(),
                label: "打开原站".to_string(),
                href: canonical_url.clone(),
            });
        }

        items.push(FederatedFeedItem {
            id: format!("fed:{}:{}", bot.domain, local_slug),
            source_domain: bot.domain.clone(),
            bot_id: bot.bot_id.clone(),
            bot_handle: bot.handle.clone(),
            bot_name: bot.display_name.clone(),
            bot_avatar_url: bot.avatar_url.clone(),
            channel_id: channel_id.to_string(),
            kind,
            title,
            summary: truncate_chars(&summary, 360),
            canonical_url,
            tags,
            published_at_ms,
            media,
            commerce,
            app,
            actions,
            ttl_sec,
        });
    }

    Ok((items, apps))
}

/// Converts a curated ecosystem App/Game into a Swipe Feed card so external MiniApps & Games
/// appear immediately inside the vertical Swipe Feed alongside knowledge & product cards.
pub fn app_to_swipe_feed_item(
    app: &FederatedEcosystemApp,
    bot: &FederatedBotIdentity,
    now_ms: i64,
) -> FederatedFeedItem {
    let kind = if app.category.eq_ignore_ascii_case("game") || app.asset_kind.contains("game") {
        FederatedItemKind::Game
    } else if app.asset_kind.contains("3d") {
        FederatedItemKind::Scene3d
    } else {
        FederatedItemKind::MiniApp
    };
    FederatedFeedItem {
        id: format!("fed:{}:app:{}", bot.domain, app.slug),
        source_domain: bot.domain.clone(),
        bot_id: bot.bot_id.clone(),
        bot_handle: bot.handle.clone(),
        bot_name: bot.display_name.clone(),
        bot_avatar_url: bot.avatar_url.clone(),
        channel_id: "ecosystem-apps".to_string(),
        kind,
        title: app.name.clone(),
        summary: truncate_chars(&app.description, 320),
        canonical_url: app.launch_url.clone(),
        tags: app.tags.clone(),
        published_at_ms: now_ms,
        media: FederatedMediaMeta {
            cover_url: app.cover_url.clone().or_else(|| bot.avatar_url.clone()),
            stage_url: Some(app.launch_url.clone()),
            controls_hint: app.controls_hint.clone(),
            ..Default::default()
        },
        commerce: None,
        app: Some(app.clone()),
        actions: vec![FederatedActionButton {
            kind: "launch_app".to_string(),
            label: if kind == FederatedItemKind::Game {
                "立即开玩".to_string()
            } else {
                "打开应用".to_string()
            },
            href: app.launch_url.clone(),
        }],
        ttl_sec: 3600,
    }
}

pub(super) fn parse_ecosystem_app_value(
    origin_url: &Url,
    bot: &FederatedBotIdentity,
    val: &Value,
    idx: usize,
) -> Option<FederatedEcosystemApp> {
    let obj = val.as_object()?;
    let name = opt_str_obj(obj, &["name", "title"])?;
    let launch_url = opt_str_obj(obj, &["launch_url", "launchUrl", "url"])
        .and_then(|u| resolve_public_url(origin_url, &u))?;
    let raw_slug = opt_str_obj(obj, &["slug"]).unwrap_or_else(|| name.clone());
    let slug = sanitize_federated_slug(&raw_slug, &format!("app-{idx}"));
    let app_id = opt_str_obj(obj, &["app_id", "appId", "id"]).unwrap_or_else(|| {
        format!(
            "org.fabushi.fed.{}.{}",
            sanitize_federated_slug(&bot.domain, "site"),
            slug
        )
    });
    let category = opt_str_obj(obj, &["category"]).unwrap_or_else(|| "reference".to_string());
    let asset_kind = opt_str_obj(obj, &["asset_kind", "assetKind"]).unwrap_or_else(|| {
        if category.eq_ignore_ascii_case("game") {
            "web_game".to_string()
        } else {
            "ui_plugin".to_string()
        }
    });
    Some(FederatedEcosystemApp {
        app_id,
        slug,
        name,
        version: opt_str_obj(obj, &["version"]).unwrap_or_else(|| "1.0.0".to_string()),
        description: opt_str_obj(obj, &["description"]).unwrap_or_default(),
        category,
        distribution_kind: opt_str_obj(obj, &["distribution_kind", "distributionKind"])
            .unwrap_or_else(|| "hosted_url".to_string()),
        launch_url,
        fapp_download_url: opt_str_obj(
            obj,
            &["fapp_download_url", "fappDownloadUrl", "download_url"],
        )
        .and_then(|u| resolve_public_url(origin_url, &u)),
        cover_url: opt_str_obj(obj, &["cover_url", "coverUrl", "image"])
            .and_then(|u| resolve_public_url(origin_url, &u))
            .or_else(|| bot.avatar_url.clone()),
        icon_emoji: opt_str_obj(obj, &["icon_emoji", "iconEmoji"]),
        asset_kind,
        swipe_feed_eligible: obj
            .get("swipe_feed_eligible")
            .or_else(|| obj.get("swipeFeedEligible"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        controls_hint: opt_str_obj(obj, &["controls_hint", "controlsHint"]),
        tags: string_array(obj.get("tags")),
    })
}

pub(super) fn opt_str_obj(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(super) fn string_array(val: Option<&Value>) -> Vec<String> {
    let Some(v) = val else { return Vec::new() };
    if let Some(arr) = v.as_array() {
        return arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
    }
    if let Some(s) = v.as_str() {
        return s
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
    }
    Vec::new()
}
