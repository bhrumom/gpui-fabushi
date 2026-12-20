//! Zero-code adapters for AI Knowledge Graph + OpenAPI 3.x (e.g. `sarvakosa.com`),
//! Google/Shopify Universal Commerce Protocol (`/.well-known/ucp`), Shopify (`/products.json`),
//! and WooCommerce Store API (`/wp-json/wc/store/v1/products`).

use std::collections::BTreeMap;

use serde_json::Value;
use url::Url;

use super::parsers::{ParsedNativeSiteManifest, opt_str_obj, string_array};
use super::parsers_web::{
    deterministic_site_bot_id, extract_origin_and_domain, parse_timestamp_ms, resolve_public_url,
    sanitize_federated_slug, strip_html_tags, truncate_chars,
};
use super::types::{
    DiscoveryTier, FederatedActionButton, FederatedBotIdentity, FederatedCommerceMeta,
    FederatedEcosystemApp, FederatedFeedChannel, FederatedFeedItem, FederatedFetchPolicy,
    FederatedItemKind, FederatedMediaMeta, FederatedSkillEndpoint, FederatedSkillSpec,
    FederationError, MAX_SKILLS_PER_FEDERATED_SITE,
};

/// Zero-code parser for AI Knowledge Graph (`/.well-known/ai-knowledge.json`) paired with
/// optional OpenAPI 3.x (`/openapi.json`) — directly powers `sarvakosa.com` onboarding.
pub fn parse_ai_knowledge_and_openapi(
    origin_url: &Url,
    ai_knowledge_bytes: &[u8],
    openapi_bytes: Option<&[u8]>,
) -> Result<ParsedNativeSiteManifest, FederationError> {
    let ai: Value = serde_json::from_slice(ai_knowledge_bytes).map_err(|e| {
        FederationError::Parse {
            source_url: format!("{origin_url}.well-known/ai-knowledge.json"),
            reason: e.to_string(),
        }
    })?;
    let openapi: Option<Value> = openapi_bytes.and_then(|b| serde_json::from_slice(b).ok());
    let (origin, domain) = extract_origin_and_domain(origin_url)?;

    let display_name = ai
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            ai.get("citationGuidelines")
                .and_then(|c| c.get("preferredAttribution"))
                .and_then(Value::as_str)
                .map(|s| s.split('(').next().unwrap_or(s).trim())
        })
        .or_else(|| {
            openapi
                .as_ref()
                .and_then(|o| o.get("info"))
                .and_then(|i| i.get("title"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&domain)
        .to_string();

    let description = openapi
        .as_ref()
        .and_then(|o| o.get("info"))
        .and_then(|i| i.get("description"))
        .and_then(Value::as_str)
        .or_else(|| ai.get("description").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let avatar_url = resolve_public_url(origin_url, "/og-image.png");
    let bot_id = deterministic_site_bot_id(&domain);

    let mut stats_lines = Vec::new();
    if let Some(stats) = ai.get("corpusStats").and_then(Value::as_object) {
        for (k, v) in stats.iter().take(8) {
            stats_lines.push(format!("- {k}: {v}"));
        }
    }
    let soul_md = format!(
        "# {display_name}\n\n你是 `{domain}` 联邦知识库机器人（Site-as-a-Bot）。\n\n{description}\n\n{}\n请严格引用站点开放 API 返回的原典链接与出处。",
        if stats_lines.is_empty() {
            String::new()
        } else {
            format!("## Corpus Capabilities\n{}", stats_lines.join("\n"))
        }
    );

    let bot = FederatedBotIdentity {
        bot_id,
        domain: domain.clone(),
        origin: origin.clone(),
        handle: format!("@{domain}"),
        display_name: display_name.clone(),
        description: truncate_chars(&description, 260),
        avatar_url: avatar_url.clone(),
        homepage_url: origin.clone(),
        soul_md,
        categories: vec!["knowledge".to_string(), "reference".to_string()],
        languages: vec!["zh-CN".to_string(), "en".to_string()],
        verified_manifest: false,
    };

    let mut skills = Vec::new();
    let domain_prefix = sanitize_federated_slug(domain.split('.').next().unwrap_or(&domain), "site");
    if let Some(paths) = openapi
        .as_ref()
        .and_then(|o| o.get("paths"))
        .and_then(Value::as_object)
    {
        for (path_key, path_item) in paths {
            if skills.len() >= MAX_SKILLS_PER_FEDERATED_SITE {
                break;
            }
            let Some(get_op) = path_item.get("get").and_then(Value::as_object) else {
                continue;
            };
            let Some(endpoint_url) = resolve_public_url(origin_url, path_key) else {
                continue;
            };
            let op_id = opt_str_obj(get_op, &["operationId"]).unwrap_or_else(|| path_key.clone());
            let slug = sanitize_federated_slug(
                &format!("{domain_prefix}-{op_id}"),
                &format!("{domain_prefix}-api"),
            );
            let summary = opt_str_obj(get_op, &["summary"]).unwrap_or_else(|| op_id.clone());
            let op_desc = opt_str_obj(get_op, &["description"]).unwrap_or_else(|| summary.clone());
            let query_param = get_op
                .get("parameters")
                .and_then(Value::as_array)
                .and_then(|params| {
                    params.iter().find_map(|p| {
                        let po = p.as_object()?;
                        let is_query = opt_str_obj(po, &["in"]).as_deref() == Some("query");
                        let name = opt_str_obj(po, &["name"])?;
                        (is_query && matches!(name.as_str(), "q" | "query" | "id" | "keyword"))
                            .then_some(name)
                    })
                });
            skills.push(FederatedSkillSpec {
                slug,
                name: truncate_chars(&summary, 80),
                description: truncate_chars(&op_desc, 220),
                triggers: vec![domain.clone(), op_id],
                instructions_md: format!(
                    "Use read-only GET `{endpoint_url}` to query authoritative records from `{domain}`."
                ),
                endpoint: Some(FederatedSkillEndpoint {
                    method: "GET".to_string(),
                    url: endpoint_url,
                    query_param,
                    static_params: BTreeMap::new(),
                }),
                source_standard: "openapi-3.x".to_string(),
            });
        }
    }

    let mut channels = Vec::new();
    if let Some(atom_url) = ai
        .get("discovery")
        .and_then(|d| d.get("atomFeed"))
        .and_then(Value::as_str)
        .and_then(|u| resolve_public_url(origin_url, u))
    {
        channels.push(FederatedFeedChannel {
            id: "atom-updates".to_string(),
            title: format!("{display_name} · 专题与更新"),
            url: atom_url,
            format: "atom".to_string(),
            default_kind: FederatedItemKind::Knowledge,
        });
    }
    if let Some(search_tmpl) = ai
        .get("endpoints")
        .and_then(|e| e.get("search"))
        .and_then(Value::as_str)
    {
        let base_search = search_tmpl.split('?').next().unwrap_or(search_tmpl);
        if let Some(search_url) = resolve_public_url(origin_url, base_search) {
            channels.push(FederatedFeedChannel {
                id: "geo-featured".to_string(),
                title: format!("{display_name} · 精选检索条目"),
                url: search_url,
                format: "geo_search".to_string(),
                default_kind: FederatedItemKind::Knowledge,
            });
        }
    }

    let app_slug = sanitize_federated_slug(&domain, "web-app");
    let apps = vec![FederatedEcosystemApp {
        app_id: format!("org.fabushi.fed.{app_slug}"),
        slug: app_slug,
        name: display_name,
        version: "1.0.0".to_string(),
        description: truncate_chars(&description, 200),
        category: "reference".to_string(),
        distribution_kind: "hosted_url".to_string(),
        launch_url: origin,
        fapp_download_url: None,
        cover_url: avatar_url,
        icon_emoji: Some("🪷".to_string()),
        asset_kind: "ui_plugin".to_string(),
        swipe_feed_eligible: true,
        controls_hint: Some("全屏浏览交互知识库 · 点击右上角或条目直接体验".to_string()),
        tags: vec!["knowledge".to_string(), "federated".to_string(), domain],
    }];

    Ok(ParsedNativeSiteManifest {
        bot,
        skills,
        apps,
        channels,
        fetch_policy: FederatedFetchPolicy::default(),
    })
}

/// Parses `sarvakosa.com`-style `/api/geo/search` JSON results into Swipe Feed items.
pub fn parse_geo_search_results(
    origin_url: &Url,
    channel_id: &str,
    bot: &FederatedBotIdentity,
    raw_bytes: &[u8],
    now_ms: i64,
) -> Vec<FederatedFeedItem> {
    let Ok(val) = serde_json::from_slice::<Value>(raw_bytes) else {
        return Vec::new();
    };
    let Some(results) = val.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, row) in results.iter().enumerate() {
        let Some(obj) = row.as_object() else { continue };
        let title = opt_str_obj(obj, &["titleZh", "title", "titleEn"]).unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let Some(canonical_url) = opt_str_obj(obj, &["canonicalUrl", "url"])
            .and_then(|u| resolve_public_url(origin_url, &u))
        else {
            continue;
        };
        let stage_url = opt_str_obj(obj, &["spaUrl"])
            .and_then(|u| resolve_public_url(origin_url, &u))
            .unwrap_or_else(|| canonical_url.clone());
        let markdown_url = opt_str_obj(obj, &["markdownUrl"])
            .and_then(|u| resolve_public_url(origin_url, &u));
        let raw_id = opt_str_obj(obj, &["slug", "id"]).unwrap_or_else(|| format!("geo-{idx}"));
        let slug = sanitize_federated_slug(&raw_id, &format!("geo-{idx}"));
        let summary = opt_str_obj(obj, &["snippet", "summary"]).unwrap_or_default();
        let entity_type = opt_str_obj(obj, &["type"]).unwrap_or_else(|| "knowledge".to_string());
        let mut tags = vec![entity_type];
        if let Some(taisho) = obj
            .get("provenance")
            .and_then(|p| p.get("taishoNo"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            tags.push(taisho.trim().to_string());
        }
        out.push(FederatedFeedItem {
            id: format!("fed:{}:{}", bot.domain, slug),
            source_domain: bot.domain.clone(),
            bot_id: bot.bot_id.clone(),
            bot_handle: bot.handle.clone(),
            bot_name: bot.display_name.clone(),
            bot_avatar_url: bot.avatar_url.clone(),
            channel_id: channel_id.to_string(),
            kind: FederatedItemKind::Knowledge,
            title,
            summary: truncate_chars(&summary, 360),
            canonical_url: canonical_url.clone(),
            tags,
            published_at_ms: now_ms - (idx as i64 * 1000),
            media: FederatedMediaMeta {
                cover_url: bot.avatar_url.clone(),
                stage_url: Some(stage_url),
                markdown_url,
                controls_hint: Some("交互阅读原典与 48kHz 梵音跟诵".to_string()),
                ..Default::default()
            },
            commerce: None,
            app: None,
            actions: vec![FederatedActionButton {
                kind: "open_url".to_string(),
                label: "进入原典跟诵".to_string(),
                href: canonical_url,
            }],
            ttl_sec: 3600,
        });
    }
    out
}

/// Zero-code parser for Shopify independent stores (`GET /products.json`).
pub fn parse_shopify_products_json(
    origin_url: &Url,
    bot: &FederatedBotIdentity,
    raw_bytes: &[u8],
    now_ms: i64,
) -> Result<Vec<FederatedFeedItem>, FederationError> {
    let val: Value = serde_json::from_slice(raw_bytes).map_err(|e| FederationError::Parse {
        source_url: format!("{origin_url}products.json"),
        reason: e.to_string(),
    })?;
    let Some(products) = val.get("products").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut items = Vec::new();
    for (idx, p) in products.iter().enumerate() {
        let Some(obj) = p.as_object() else { continue };
        let title = opt_str_obj(obj, &["title"]).unwrap_or_default();
        let handle = opt_str_obj(obj, &["handle"]).unwrap_or_else(|| format!("product-{idx}"));
        if title.is_empty() {
            continue;
        }
        let Some(canonical_url) = resolve_public_url(origin_url, &format!("/products/{handle}"))
        else {
            continue;
        };
        let summary = opt_str_obj(obj, &["body_html"])
            .map(|h| strip_html_tags(&h))
            .unwrap_or_default();
        let mut gallery = Vec::new();
        if let Some(imgs) = obj.get("images").and_then(Value::as_array) {
            for img in imgs.iter().take(6) {
                if let Some(src) = img
                    .get("src")
                    .and_then(Value::as_str)
                    .and_then(|u| resolve_public_url(origin_url, u))
                {
                    gallery.push(src);
                }
            }
        }
        let cover_url = gallery.first().cloned().or_else(|| bot.avatar_url.clone());
        let first_var = obj
            .get("variants")
            .and_then(Value::as_array)
            .and_then(|v| v.first())
            .and_then(Value::as_object);
        let price_cents = first_var
            .and_then(|v| opt_str_obj(v, &["price"]))
            .and_then(|s| parse_decimal_to_cents(&s))
            .unwrap_or(0);
        let original_price_cents = first_var
            .and_then(|v| opt_str_obj(v, &["compare_at_price"]))
            .and_then(|s| parse_decimal_to_cents(&s))
            .filter(|&orig| orig > price_cents);
        let available = first_var
            .and_then(|v| v.get("available").and_then(Value::as_bool))
            .unwrap_or(true);
        let sku = first_var.and_then(|v| opt_str_obj(v, &["sku"]));
        let checkout_url = first_var
            .and_then(|v| v.get("id").and_then(Value::as_i64))
            .and_then(|vid| {
                resolve_public_url(origin_url, &format!("/cart/{vid}:1?utm_source=fabushi"))
            })
            .unwrap_or_else(|| canonical_url.clone());
        let mut tags = string_array(obj.get("tags"));
        if let Some(ptype) = opt_str_obj(obj, &["product_type"])
            && !tags.contains(&ptype)
        {
            tags.push(ptype);
        }
        let published_at_ms = parse_timestamp_ms(
            opt_str_obj(obj, &["published_at", "updated_at"]).as_deref(),
            now_ms,
        );
        let local_slug = sanitize_federated_slug(&handle, &format!("prod-{idx}"));
        items.push(FederatedFeedItem {
            id: format!("fed:{}:{}", bot.domain, local_slug),
            source_domain: bot.domain.clone(),
            bot_id: bot.bot_id.clone(),
            bot_handle: bot.handle.clone(),
            bot_name: bot.display_name.clone(),
            bot_avatar_url: bot.avatar_url.clone(),
            channel_id: "shopify-products".to_string(),
            kind: FederatedItemKind::Product,
            title,
            summary: truncate_chars(&summary, 320),
            canonical_url: canonical_url.clone(),
            tags,
            published_at_ms,
            media: FederatedMediaMeta {
                cover_url,
                gallery_urls: gallery,
                stage_url: Some(canonical_url.clone()),
                controls_hint: Some("独立站实时商品 · 点击直达结账".to_string()),
                ..Default::default()
            },
            commerce: Some(FederatedCommerceMeta {
                price_cents,
                original_price_cents,
                currency: "USD".to_string(),
                availability: if available {
                    "https://schema.org/InStock".to_string()
                } else {
                    "https://schema.org/OutOfStock".to_string()
                },
                sku,
                verify_url: resolve_public_url(origin_url, &format!("/products/{handle}.json")),
                checkout_url: Some(checkout_url.clone()),
                ucp_profile: None,
            }),
            app: None,
            actions: vec![
                FederatedActionButton {
                    kind: "buy".to_string(),
                    label: format!("立即购买 {}", format_minor_price(price_cents, "USD")),
                    href: checkout_url,
                },
                FederatedActionButton {
                    kind: "open_url".to_string(),
                    label: "商品详情".to_string(),
                    href: canonical_url,
                },
            ],
            ttl_sec: 300,
        });
    }
    Ok(items)
}

/// Zero-code parser for WooCommerce Store API (`GET /wp-json/wc/store/v1/products`).
pub fn parse_woocommerce_products_json(
    origin_url: &Url,
    bot: &FederatedBotIdentity,
    raw_bytes: &[u8],
    now_ms: i64,
) -> Result<Vec<FederatedFeedItem>, FederationError> {
    let val: Value = serde_json::from_slice(raw_bytes).map_err(|e| FederationError::Parse {
        source_url: format!("{origin_url}wp-json/wc/store/v1/products"),
        reason: e.to_string(),
    })?;
    let Some(products) = val.as_array() else {
        return Ok(Vec::new());
    };
    let mut items = Vec::new();
    for (idx, p) in products.iter().enumerate() {
        let Some(obj) = p.as_object() else { continue };
        let title = opt_str_obj(obj, &["name"]).unwrap_or_default();
        let Some(canonical_url) =
            opt_str_obj(obj, &["permalink"]).and_then(|u| resolve_public_url(origin_url, &u))
        else {
            continue;
        };
        if title.is_empty() {
            continue;
        }
        let summary = opt_str_obj(obj, &["short_description", "description"])
            .map(|h| strip_html_tags(&h))
            .unwrap_or_default();
        let prices = obj.get("prices").and_then(Value::as_object);
        let price_cents = prices
            .and_then(|pr| opt_str_obj(pr, &["price"]))
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let currency = prices
            .and_then(|pr| opt_str_obj(pr, &["currency_code"]))
            .unwrap_or_else(|| "USD".to_string());
        let in_stock = obj
            .get("is_in_stock")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let gallery: Vec<String> = obj
            .get("images")
            .and_then(Value::as_array)
            .map(|imgs| {
                imgs.iter()
                    .filter_map(|i| {
                        i.get("src")
                            .and_then(Value::as_str)
                            .and_then(|u| resolve_public_url(origin_url, u))
                    })
                    .take(6)
                    .collect()
            })
            .unwrap_or_default();
        let raw_id = obj
            .get("id")
            .and_then(Value::as_i64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| format!("woo-{idx}"));
        let slug = sanitize_federated_slug(&raw_id, &format!("woo-{idx}"));
        items.push(FederatedFeedItem {
            id: format!("fed:{}:{}", bot.domain, slug),
            source_domain: bot.domain.clone(),
            bot_id: bot.bot_id.clone(),
            bot_handle: bot.handle.clone(),
            bot_name: bot.display_name.clone(),
            bot_avatar_url: bot.avatar_url.clone(),
            channel_id: "woocommerce-products".to_string(),
            kind: FederatedItemKind::Product,
            title,
            summary: truncate_chars(&summary, 320),
            canonical_url: canonical_url.clone(),
            tags: vec!["store".to_string(), "woocommerce".to_string()],
            published_at_ms: now_ms - (idx as i64 * 1000),
            media: FederatedMediaMeta {
                cover_url: gallery.first().cloned().or_else(|| bot.avatar_url.clone()),
                gallery_urls: gallery,
                stage_url: Some(canonical_url.clone()),
                controls_hint: Some("WooCommerce 独立站商品 · 点击直达购买".to_string()),
                ..Default::default()
            },
            commerce: Some(FederatedCommerceMeta {
                price_cents,
                original_price_cents: None,
                currency: currency.clone(),
                availability: if in_stock {
                    "https://schema.org/InStock".to_string()
                } else {
                    "https://schema.org/OutOfStock".to_string()
                },
                sku: opt_str_obj(obj, &["sku"]),
                verify_url: None,
                checkout_url: Some(canonical_url.clone()),
                ucp_profile: None,
            }),
            app: None,
            actions: vec![FederatedActionButton {
                kind: "buy".to_string(),
                label: format!("立即购买 {}", format_minor_price(price_cents, &currency)),
                href: canonical_url,
            }],
            ttl_sec: 300,
        });
    }
    Ok(items)
}

/// Parses a Google/Shopify Universal Commerce Protocol (`/.well-known/ucp`) business profile,
/// extracting protocol version and read-only catalog/commerce Skills.
pub fn parse_ucp_profile_json(
    origin_url: &Url,
    domain: &str,
    raw_bytes: &[u8],
) -> Option<(String, Vec<FederatedSkillSpec>)> {
    let val: Value = serde_json::from_slice(raw_bytes).ok()?;
    let ucp = val.get("ucp")?.as_object()?;
    let version = opt_str_obj(ucp, &["version"])?;
    let mut skills = Vec::new();
    let prefix = sanitize_federated_slug(domain.split('.').next().unwrap_or(domain), "shop");
    if let Some(services) = ucp.get("services").and_then(Value::as_object) {
        for (svc_name, bindings) in services {
            let Some(arr) = bindings.as_array() else { continue };
            for binding in arr {
                let Some(bo) = binding.as_object() else { continue };
                let transport = opt_str_obj(bo, &["transport"]).unwrap_or_default();
                let endpoint = opt_str_obj(bo, &["endpoint"])
                    .and_then(|u| resolve_public_url(origin_url, &u));
                if transport.eq_ignore_ascii_case("rest")
                    && let Some(ep_url) = endpoint
                {
                    skills.push(FederatedSkillSpec {
                        slug: sanitize_federated_slug(
                            &format!("{prefix}-ucp-catalog"),
                            "ucp-catalog",
                        ),
                        name: format!("{domain} UCP Commerce ({svc_name})"),
                        description: format!(
                            "Universal Commerce Protocol ({version}) discovery & catalog capability for {domain}."
                        ),
                        triggers: vec!["商品".to_string(), "购物".to_string(), domain.to_string()],
                        instructions_md: format!(
                            "Business advertises UCP `{version}` REST service `{svc_name}` at `{ep_url}`."
                        ),
                        endpoint: Some(FederatedSkillEndpoint {
                            method: "GET".to_string(),
                            url: ep_url,
                            query_param: Some("q".to_string()),
                            static_params: BTreeMap::new(),
                        }),
                        source_standard: format!("ucp/{version}"),
                    });
                }
            }
        }
    }
    Some((version, skills))
}

/// Derives zero-code discovery tier from detected open protocol signals.
pub fn infer_zero_code_tier(
    has_ai_knowledge: bool,
    has_ucp: bool,
    has_shopify: bool,
    has_woo: bool,
) -> DiscoveryTier {
    if has_ai_knowledge {
        DiscoveryTier::ZeroCodeAiKnowledge
    } else if has_ucp {
        DiscoveryTier::ZeroCodeUcpCommerce
    } else if has_shopify {
        DiscoveryTier::ZeroCodeShopifyStore
    } else if has_woo {
        DiscoveryTier::ZeroCodeWooCommerce
    } else {
        DiscoveryTier::ZeroCodeWebFeed
    }
}

pub fn parse_decimal_to_cents(raw: &str) -> Option<i64> {
    let cleaned = raw.trim().replace(',', "");
    let mut parts = cleaned.split('.');
    let major: i64 = parts.next()?.parse().ok()?;
    let minor_str = parts.next().unwrap_or("0");
    let padded = format!("{minor_str}00");
    let minor: i64 = padded.get(0..2)?.parse().ok()?;
    major
        .checked_mul(100)?
        .checked_add(if major < 0 { -minor } else { minor })
}

pub fn format_minor_price(cents: i64, currency: &str) -> String {
    let symbol = match currency.to_ascii_uppercase().as_str() {
        "CNY" | "RMB" => "¥",
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" => "¥",
        _ => "",
    };
    let major = cents / 100;
    let minor = (cents % 100).abs();
    if symbol.is_empty() {
        format!("{major}.{minor:02} {currency}")
    } else {
        format!("{symbol}{major}.{minor:02}")
    }
}
