//! SSRF-hardened live discovery, feed ingestion, and controlled Skill invocation engine
//! backed strictly by [`crate::security::SafeHttpClient`].

use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use reqwest::header::{ACCEPT, CONTENT_TYPE, ETAG, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use url::Url;

use crate::security::SafeHttpClient;
use crate::security::policy::{SafeHttpConfig, SafeHttpResponse};

use super::parsers::{
    ParsedNativeSiteManifest, app_to_swipe_feed_item, parse_json_feed_v1_1,
    parse_native_site_manifest,
};
use super::parsers_commerce::{
    infer_zero_code_tier, parse_ai_knowledge_and_openapi, parse_geo_search_results,
    parse_shopify_products_json, parse_ucp_profile_json, parse_woocommerce_products_json,
};
use super::parsers_web::{
    deterministic_site_bot_id, ensure_same_origin_public_url, extract_origin_and_domain,
    normalize_site_input_url, parse_atom_or_rss_xml, parse_html_discovery_meta,
    sanitize_federated_slug, truncate_chars,
};
use super::types::{
    DiscoveredSiteBundle, DiscoveryTier, FederatedBotIdentity, FederatedEcosystemApp,
    FederatedFeedChannel, FederatedFeedItem, FederatedFetchPolicy, FederatedItemKind,
    FederatedSkillSpec, FederationError, MAX_APPS_PER_FEDERATED_SITE,
    MAX_FEDERATION_RESPONSE_BYTES, MAX_ITEMS_PER_FEDERATED_SITE, MAX_SKILLS_PER_FEDERATED_SITE,
    SkillInvocationResult,
};

/// Builds a bounded, SSRF-hardened [`SafeHttpClient`] dedicated to federation discovery & sync.
pub fn build_federation_http_client() -> Result<SafeHttpClient, FederationError> {
    let config = SafeHttpConfig {
        timeout: Duration::from_secs(12),
        max_redirects: 4,
        max_response_bytes: MAX_FEDERATION_RESPONSE_BYTES,
        user_agent: "Fabushi-Federation/1.0 (+https://fabushi.ai)".to_string(),
    };
    SafeHttpClient::new(config).map_err(|e| FederationError::Network {
        url: "federation-http-client".to_string(),
        reason: e.to_string(),
    })
}

/// Discovers any public website (native `fabushi.site/v1`, AI Knowledge/OpenAPI such as
/// `sarvakosa.com`, UCP commerce, Shopify, WooCommerce, JSON Feed, Atom/RSS, or Web App)
/// and returns a normalized [`DiscoveredSiteBundle`] ready for Bot + Skill + Swipe Feed onboarding.
pub async fn discover_site(
    client: &SafeHttpClient,
    raw_input: &str,
) -> Result<DiscoveredSiteBundle, FederationError> {
    let input_url = normalize_site_input_url(raw_input)?;
    let (origin, domain) = extract_origin_and_domain(&input_url)?;
    let origin_url = Url::parse(&origin).map_err(|e| FederationError::InvalidUrl {
        url: origin.clone(),
        reason: e.to_string(),
    })?;
    let now_ms = Utc::now().timestamp_millis();

    // 1. Direct manifest or native `.well-known/fabushi.json` / `.well-known/fabushi-feed.json`
    let mut native_candidates = Vec::new();
    let lower_path = input_url.path().to_ascii_lowercase();
    if lower_path.ends_with("/fabushi.json") || lower_path.ends_with("/fabushi-feed.json") {
        native_candidates.push(input_url.to_string());
    }
    native_candidates.push(format!("{origin}/.well-known/fabushi.json"));
    native_candidates.push(format!("{origin}/.well-known/fabushi-feed.json"));

    for candidate in native_candidates {
        if let Some(resp) = try_fetch_ok(client, &candidate, "application/json").await {
            if let Ok(parsed) = parse_native_site_manifest(&origin_url, &candidate, &resp.body) {
                let etag = extract_etag(&resp);
                let mut items = Vec::new();
                let mut apps = parsed.apps.clone();
                ingest_channels(
                    client,
                    &origin_url,
                    &parsed.bot,
                    &parsed.channels,
                    &mut items,
                    &mut apps,
                    now_ms,
                )
                .await;
                append_app_cards(&apps, &parsed.bot, &mut items, now_ms);
                dedup_and_cap_items(&mut items);
                return Ok(DiscoveredSiteBundle {
                    input_url: input_url.to_string(),
                    discovery_tier: DiscoveryTier::NativeSiteV1,
                    bot: parsed.bot,
                    skills: parsed.skills,
                    apps,
                    channels: parsed.channels,
                    items,
                    fetch_policy: parsed.fetch_policy,
                    ucp_version: None,
                    etag,
                });
            }
        }
    }

    // 2. Direct JSON Feed or Atom/RSS URL passed explicitly by user
    if lower_path.ends_with(".json") && !lower_path.contains("products.json") {
        if let Some(resp) = try_fetch_ok(client, input_url.as_str(), "application/feed+json, application/json").await {
            let bot = fallback_bot_identity(&origin, &domain, None, None, None);
            if let Ok((mut items, apps)) = parse_json_feed_v1_1(
                &origin_url,
                "direct-json-feed",
                FederatedItemKind::Knowledge,
                &bot,
                &resp.body,
                now_ms,
            ) {
                if !items.is_empty() {
                    append_app_cards(&apps, &bot, &mut items, now_ms);
                    dedup_and_cap_items(&mut items);
                    return Ok(DiscoveredSiteBundle {
                        input_url: input_url.to_string(),
                        discovery_tier: DiscoveryTier::ZeroCodeWebFeed,
                        bot,
                        skills: Vec::new(),
                        apps,
                        channels: vec![FederatedFeedChannel {
                            id: "direct-json-feed".to_string(),
                            title: format!("{domain} Feed"),
                            url: input_url.to_string(),
                            format: "json_feed".to_string(),
                            default_kind: FederatedItemKind::Knowledge,
                        }],
                        items,
                        fetch_policy: FederatedFetchPolicy::default(),
                        ucp_version: None,
                        etag: extract_etag(&resp),
                    });
                }
            }
        }
    }

    // 3. Tier 0A: AI Knowledge Graph + OpenAPI (e.g. `sarvakosa.com`)
    let ai_url = format!("{origin}/.well-known/ai-knowledge.json");
    let openapi_url = format!("{origin}/openapi.json");
    let ucp_url = format!("{origin}/.well-known/ucp");
    let shopify_url = format!("{origin}/products.json?limit=25");
    let woo_url = format!("{origin}/wp-json/wc/store/v1/products?per_page=25");

    let (ai_resp, ucp_resp) = tokio::join!(
        try_fetch_ok(client, &ai_url, "application/json"),
        try_fetch_ok(client, &ucp_url, "application/json"),
    );

    if let Some(ai) = ai_resp {
        let openapi_resp = try_fetch_ok(client, &openapi_url, "application/json").await;
        if let Ok(parsed) = parse_ai_knowledge_and_openapi(
            &origin_url,
            &ai.body,
            openapi_resp.as_ref().map(|r| r.body.as_slice()),
        ) {
            return finalize_ai_knowledge_bundle(
                client,
                &origin_url,
                &input_url,
                parsed,
                ucp_resp.as_ref(),
                extract_etag(&ai),
                now_ms,
            )
            .await;
        }
    }

    // 4. Tier 0B & 0C: Shopify / WooCommerce / UCP / HTML `<link rel="alternate">`
    let (shopify_resp, woo_resp, home_resp) = tokio::join!(
        try_fetch_ok(client, &shopify_url, "application/json"),
        try_fetch_ok(client, &woo_url, "application/json"),
        try_fetch_ok(client, &origin, "text/html,application/xhtml+xml"),
    );

    let html_meta = home_resp
        .as_ref()
        .and_then(|r| std::str::from_utf8(&r.body).ok())
        .map(|html| parse_html_discovery_meta(&origin_url, html))
        .unwrap_or_default();

    let mut bot = fallback_bot_identity(
        &origin,
        &domain,
        html_meta.title.clone(),
        html_meta.description.clone(),
        html_meta.og_image_url.clone().or(html_meta.icon_url.clone()),
    );
    let mut skills = Vec::new();
    let mut channels = Vec::new();
    let mut items = Vec::new();
    let mut apps = Vec::new();
    let mut ucp_version = None;
    let mut has_shopify = false;
    let mut has_woo = false;

    if let Some(ucp) = ucp_resp.as_ref() {
        if let Some((ver, ucp_skills)) = parse_ucp_profile_json(&origin_url, &domain, &ucp.body) {
            ucp_version = Some(ver);
            skills.extend(ucp_skills);
        }
    }

    if let Some(shop) = shopify_resp.as_ref() {
        if let Ok(shop_items) = parse_shopify_products_json(&origin_url, &bot, &shop.body, now_ms) {
            if !shop_items.is_empty() {
                has_shopify = true;
                channels.push(FederatedFeedChannel {
                    id: "shopify-products".to_string(),
                    title: format!("{} · 独立站商品", bot.display_name),
                    url: shopify_url.clone(),
                    format: "shopify".to_string(),
                    default_kind: FederatedItemKind::Product,
                });
                items.extend(shop_items);
                bot.categories.push("commerce".to_string());
            }
        }
    }

    if !has_shopify {
        if let Some(woo) = woo_resp.as_ref() {
            if let Ok(woo_items) =
                parse_woocommerce_products_json(&origin_url, &bot, &woo.body, now_ms)
            {
                if !woo_items.is_empty() {
                    has_woo = true;
                    channels.push(FederatedFeedChannel {
                        id: "woocommerce-products".to_string(),
                        title: format!("{} · 独立站商品", bot.display_name),
                        url: woo_url.clone(),
                        format: "woocommerce".to_string(),
                        default_kind: FederatedItemKind::Product,
                    });
                    items.extend(woo_items);
                    bot.categories.push("commerce".to_string());
                }
            }
        }
    }

    for (idx, (feed_url, fmt)) in html_meta.alternate_feeds.iter().take(2).enumerate() {
        channels.push(FederatedFeedChannel {
            id: format!("web-feed-{idx}"),
            title: format!("{} · 订阅流", bot.display_name),
            url: feed_url.clone(),
            format: fmt.clone(),
            default_kind: FederatedItemKind::Knowledge,
        });
    }

    let feed_channels: Vec<FederatedFeedChannel> = channels
        .iter()
        .filter(|c| matches!(c.format.as_str(), "json_feed" | "atom" | "rss"))
        .cloned()
        .collect();
    ingest_channels(
        client,
        &origin_url,
        &bot,
        &feed_channels,
        &mut items,
        &mut apps,
        now_ms,
    )
    .await;

    // Always register the site itself as a HostedUrl interactive web app so even single-page
    // web games / tools can immediately be launched & swiped.
    if apps.is_empty() {
        let slug = sanitize_federated_slug(&domain, "site-app");
        let is_game_hint = bot.display_name.to_ascii_lowercase().contains("game")
            || bot.description.to_ascii_lowercase().contains("game")
            || bot.display_name.contains("游戏");
        apps.push(FederatedEcosystemApp {
            app_id: format!("org.fabushi.fed.{slug}"),
            slug,
            name: bot.display_name.clone(),
            version: "1.0.0".to_string(),
            description: truncate_chars(&bot.description, 200),
            category: if is_game_hint {
                "game".to_string()
            } else if has_shopify || has_woo {
                "commerce".to_string()
            } else {
                "reference".to_string()
            },
            distribution_kind: "hosted_url".to_string(),
            launch_url: input_url.to_string(),
            fapp_download_url: None,
            cover_url: bot.avatar_url.clone(),
            icon_emoji: Some(if is_game_hint {
                "🎮".to_string()
            } else if has_shopify || has_woo {
                "🛍️".to_string()
            } else {
                "🌐".to_string()
            }),
            asset_kind: if is_game_hint {
                "web_game".to_string()
            } else {
                "ui_plugin".to_string()
            },
            swipe_feed_eligible: true,
            controls_hint: Some("全屏交互浏览原站内容 · 支持直接点击操作".to_string()),
            tags: vec![domain.clone(), "federated".to_string()],
        });
    }

    if items.is_empty() && home_resp.is_none() && ucp_resp.is_none() && !has_shopify && !has_woo {
        return Err(FederationError::Network {
            url: input_url.to_string(),
            reason: "site did not return a reachable manifest, feed, storefront API, or HTML landing page".to_string(),
        });
    }

    append_app_cards(&apps, &bot, &mut items, now_ms);
    dedup_and_cap_items(&mut items);
    skills.truncate(MAX_SKILLS_PER_FEDERATED_SITE);
    apps.truncate(MAX_APPS_PER_FEDERATED_SITE);

    let tier = infer_zero_code_tier(false, ucp_version.is_some(), has_shopify, has_woo);
    Ok(DiscoveredSiteBundle {
        input_url: input_url.to_string(),
        discovery_tier: tier,
        bot,
        skills,
        apps,
        channels,
        items,
        fetch_policy: FederatedFetchPolicy::default(),
        ucp_version,
        etag: home_resp.as_ref().and_then(extract_etag),
    })
}

async fn finalize_ai_knowledge_bundle(
    client: &SafeHttpClient,
    origin_url: &Url,
    input_url: &Url,
    mut parsed: ParsedNativeSiteManifest,
    ucp_resp: Option<&SafeHttpResponse>,
    etag: Option<String>,
    now_ms: i64,
) -> Result<DiscoveredSiteBundle, FederationError> {
    let mut ucp_version = None;
    if let Some(ucp) = ucp_resp {
        if let Some((ver, ucp_skills)) =
            parse_ucp_profile_json(origin_url, &parsed.bot.domain, &ucp.body)
        {
            ucp_version = Some(ver);
            parsed.skills.extend(ucp_skills);
        }
    }
    let mut items = Vec::new();
    let mut apps = parsed.apps.clone();
    ingest_channels(
        client,
        origin_url,
        &parsed.bot,
        &parsed.channels,
        &mut items,
        &mut apps,
        now_ms,
    )
    .await;
    append_app_cards(&apps, &parsed.bot, &mut items, now_ms);
    dedup_and_cap_items(&mut items);
    parsed.skills.truncate(MAX_SKILLS_PER_FEDERATED_SITE);
    apps.truncate(MAX_APPS_PER_FEDERATED_SITE);
    Ok(DiscoveredSiteBundle {
        input_url: input_url.to_string(),
        discovery_tier: DiscoveryTier::ZeroCodeAiKnowledge,
        bot: parsed.bot,
        skills: parsed.skills,
        apps,
        channels: parsed.channels,
        items,
        fetch_policy: parsed.fetch_policy,
        ucp_version,
        etag,
    })
}

async fn ingest_channels(
    client: &SafeHttpClient,
    origin_url: &Url,
    bot: &FederatedBotIdentity,
    channels: &[FederatedFeedChannel],
    items: &mut Vec<FederatedFeedItem>,
    apps: &mut Vec<FederatedEcosystemApp>,
    now_ms: i64,
) {
    for ch in channels.iter().take(4) {
        match ch.format.as_str() {
            "json_feed" => {
                if let Some(resp) = try_fetch_ok(client, &ch.url, "application/feed+json, application/json").await {
                    if let Ok((parsed_items, parsed_apps)) = parse_json_feed_v1_1(
                        origin_url,
                        &ch.id,
                        ch.default_kind,
                        bot,
                        &resp.body,
                        now_ms,
                    ) {
                        items.extend(parsed_items);
                        for app in parsed_apps {
                            if !apps.iter().any(|a| a.app_id == app.app_id) {
                                apps.push(app);
                            }
                        }
                    }
                }
            }
            "atom" | "rss" => {
                if let Some(resp) = try_fetch_ok(client, &ch.url, "application/atom+xml, application/rss+xml, application/xml").await {
                    if let Ok(xml) = std::str::from_utf8(&resp.body) {
                        items.extend(parse_atom_or_rss_xml(
                            origin_url,
                            &ch.id,
                            ch.default_kind,
                            bot,
                            xml,
                            now_ms,
                        ));
                    }
                }
            }
            "geo_search" => {
                // Pull high-signal featured entities (e.g. flagship dharanis on sarvakosa.com)
                let featured_queries = ["大悲咒", "心经", "楞严咒"];
                for q in featured_queries {
                    let mut url = match Url::parse(&ch.url) {
                        Ok(u) => u,
                        Err(_) => continue,
                    };
                    url.query_pairs_mut()
                        .append_pair("q", q)
                        .append_pair("type", "all")
                        .append_pair("limit", "4");
                    if let Some(resp) = try_fetch_ok(client, url.as_str(), "application/json").await {
                        items.extend(parse_geo_search_results(
                            origin_url,
                            &ch.id,
                            bot,
                            &resp.body,
                            now_ms,
                        ));
                    }
                }
            }
            _ => {}
        }
    }
}

/// Executes a controlled, same-origin, read-only `GET` invocation against a federated Bot Skill.
pub async fn invoke_readonly_skill_endpoint(
    client: &SafeHttpClient,
    bot: &FederatedBotIdentity,
    skill: &FederatedSkillSpec,
    query_value: Option<&str>,
) -> Result<SkillInvocationResult, FederationError> {
    let ep = skill
        .endpoint
        .as_ref()
        .ok_or_else(|| FederationError::SkillNotCallable {
            slug: skill.slug.clone(),
        })?;
    if !ep.method.eq_ignore_ascii_case("GET") {
        return Err(FederationError::SkillNotCallable {
            slug: skill.slug.clone(),
        });
    }
    let mut target = ensure_same_origin_public_url(&bot.origin, &ep.url)?;
    {
        let mut pairs = target.query_pairs_mut();
        for (k, v) in &ep.static_params {
            pairs.append_pair(k, v);
        }
        if let Some(qparam) = ep.query_param.as_deref()
            && let Some(qval) = query_value.map(str::trim).filter(|s| !s.is_empty())
        {
            pairs.append_pair(qparam, qval);
        }
    }
    let req_url = target.to_string();
    let resp = client
        .get(&req_url)
        .await
        .map_err(|e| FederationError::Network {
            url: req_url.clone(),
            reason: e.to_string(),
        })?;
    let content_type = resp
        .headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let payload: Value = if let Ok(v) = serde_json::from_slice::<Value>(&resp.body) {
        v
    } else {
        let text = String::from_utf8_lossy(&resp.body);
        json!({ "text": truncate_chars(&text, 4096) })
    };
    Ok(SkillInvocationResult {
        domain: bot.domain.clone(),
        bot_id: bot.bot_id.clone(),
        skill_slug: skill.slug.clone(),
        request_url: req_url,
        status_code: resp.status.as_u16(),
        content_type,
        payload,
        untrusted_external_data: true,
    })
}

async fn try_fetch_ok(
    client: &SafeHttpClient,
    url: &str,
    accept: &str,
) -> Option<SafeHttpResponse> {
    let mut headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(accept) {
        headers.insert(ACCEPT, val);
    }
    let resp = client
        .send_with_redirects(
            reqwest::Method::GET,
            url,
            Some(headers),
            None,
            4,
            MAX_FEDERATION_RESPONSE_BYTES,
        )
        .await
        .ok()?;
    if !resp.status.is_success() || resp.body.is_empty() {
        return None;
    }
    Some(resp)
}

fn extract_etag(resp: &SafeHttpResponse) -> Option<String> {
    resp.headers
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn fallback_bot_identity(
    origin: &str,
    domain: &str,
    title: Option<String>,
    description: Option<String>,
    avatar_url: Option<String>,
) -> FederatedBotIdentity {
    let display_name = title
        .map(|t| truncate_chars(&t, 72))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| domain.to_string());
    let desc = description
        .map(|d| truncate_chars(&d, 260))
        .unwrap_or_default();
    let soul_md = format!(
        "# {display_name}\n\n你是来自 `{domain}` 的外部联邦站点机器人（Site-as-a-Bot）。\n\n{desc}\n"
    );
    FederatedBotIdentity {
        bot_id: deterministic_site_bot_id(domain),
        domain: domain.to_string(),
        origin: origin.to_string(),
        handle: format!("@{domain}"),
        display_name,
        description: desc,
        avatar_url,
        homepage_url: origin.to_string(),
        soul_md,
        categories: vec!["web".to_string()],
        languages: vec!["zh-CN".to_string(), "en".to_string()],
        verified_manifest: false,
    }
}

fn append_app_cards(
    apps: &[FederatedEcosystemApp],
    bot: &FederatedBotIdentity,
    items: &mut Vec<FederatedFeedItem>,
    now_ms: i64,
) {
    for app in apps {
        if app.swipe_feed_eligible {
            items.insert(0, app_to_swipe_feed_item(app, bot, now_ms));
        }
    }
}

fn dedup_and_cap_items(items: &mut Vec<FederatedFeedItem>) {
    let mut seen = HashSet::with_capacity(items.len());
    items.retain(|item| seen.insert(item.id.clone()));
    items.truncate(MAX_ITEMS_PER_FEDERATED_SITE);
}
