//! Canonical HTTP routes for Fabushi Shop / Goods ("商品" / `/api/v1/fabushi/shop/*`).
//!
//! All endpoints require `AuthBearer` and enforce host-verified seller attribution:
//! - Human sellers ALWAYS derive `seller_actor_id = "user:<caller_uid>"`, `seller_kind = "human"`,
//!   and display name / avatar from the authenticated server user record (never trusting spoofed input).
//! - Bot sellers verify caller ownership (`owner_user_id == caller_uid`, official default bot `777_000`,
//!   or server admin) against `bots_registry`, `FabushiBotHost`, and recorded seller ownership before
//!   attributing `seller_actor_id = "bot:<bot_id>"`.
//! - All `cover_image_url`, `images`, and `seller_avatar_url` values are validated fail-closed via
//!   `fabushi_harness::feed::goods_tools::validate_goods_image_url` (public HTTP(S) SSRF checks or
//!   strict relative `/api/v1/media/*`) plus per-caller media access verification.

use std::sync::Arc;

use axum::{
    Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::get,
};
use fabushi_harness::feed::goods_tools::{
    MAX_GOODS_CATEGORY_CHARS, MAX_GOODS_STOCK, validate_goods_image_url,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::fabushi_shop_contracts::{
    CreateShopGoodsRequest, DEFAULT_SHOP_CURRENCY, DEFAULT_SHOP_GOODS_CATEGORY,
    DeleteShopGoodsResponse, FabushiShopGoodsStatus, MAX_SHOP_GOODS_DESCRIPTION_CHARS,
    MAX_SHOP_GOODS_IMAGES, MAX_SHOP_GOODS_PRICE_CENTS, MAX_SHOP_GOODS_TITLE_CHARS,
    ShopGoodsListQuery, ShopGoodsListResponse, ShopGoodsMutationResponse, UpdateShopGoodsRequest,
};

use crate::db::miniapp_store::BOTFATHER_USER_ID;
use crate::db::moments_store::{OFFICIAL_DEFAULT_BOT_USER_ID, extract_server_media_id};
use crate::db::shop_store::{NewShopGoodsInput, ShopGoodsPatchInput};
use crate::routes::hermes::caller_is_admin;
use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer};

const MAX_SHOP_BODY_BYTES: usize = 256 * 1024;
const MAX_SELLER_NAME_CHARS: usize = 120;

/// Builds the Axum router mounting all canonical `/api/v1/fabushi/shop/*` routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/fabushi/shop/goods",
            get(shop_goods_list).post(shop_goods_create),
        )
        .route(
            "/api/v1/fabushi/shop/goods/{id}",
            get(shop_goods_get)
                .put(shop_goods_update)
                .delete(shop_goods_delete),
        )
        .layer(DefaultBodyLimit::max(MAX_SHOP_BODY_BYTES))
}

#[derive(Debug, Clone)]
struct VerifiedShopSeller {
    owner_user_id: i64,
    seller_actor_id: String,
    seller_kind: String,
    seller_bot_id: Option<String>,
    seller_name: String,
    seller_avatar_url: Option<String>,
}

/// `GET /api/v1/fabushi/shop/goods`
async fn shop_goods_list(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Query(query): Query<ShopGoodsListQuery>,
) -> Response {
    match state
        .db
        .list_shop_goods_for_viewer(&query, auth.user_id.0 as i64)
    {
        Ok((goods, total)) => Json(ShopGoodsListResponse { goods, total }).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `GET /api/v1/fabushi/shop/goods/{id}`
async fn shop_goods_get(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(goods_id): Path<String>,
) -> Response {
    let gid = goods_id.trim();
    if gid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_goods_id",
            "Goods id cannot be empty",
        );
    }
    match state
        .db
        .get_shop_goods_for_viewer(gid, auth.user_id.0 as i64)
    {
        Ok(Some(goods)) => Json(ShopGoodsMutationResponse { goods }).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "not_found", "Shop goods not found"),
        Err(err) => map_telegram_err(err),
    }
}

/// `POST /api/v1/fabushi/shop/goods`
async fn shop_goods_create(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Json(req): Json<CreateShopGoodsRequest>,
) -> Response {
    let title = match validate_title(&req.title) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let description = match validate_description(&req.description) {
        Ok(d) => d,
        Err(resp) => return resp,
    };
    if let Err(resp) = validate_price_cents(req.price_cents) {
        return resp;
    }
    if let Err(resp) = validate_stock(req.stock) {
        return resp;
    }
    let currency = match validate_currency(&req.currency) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let category = match validate_category(req.category.as_deref()) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let images = match validate_images_list(&state, auth.user_id, &req.images) {
        Ok(imgs) => imgs,
        Err(resp) => return resp,
    };
    let cover_image_url = match validate_optional_image_url(
        &state,
        auth.user_id,
        req.cover_image_url.as_deref(),
        "cover_image_url",
    ) {
        Ok(url) => url,
        Err(resp) => return resp,
    };

    let seller = match resolve_verified_seller(
        &state,
        auth.user_id,
        req.seller_kind.as_deref(),
        req.seller_bot_id.as_deref(),
        req.seller_name.as_deref(),
        req.seller_avatar_url.as_deref(),
    ) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let status = req.status.unwrap_or(FabushiShopGoodsStatus::OnSale);
    let visibility = req.visibility;
    let effective_mod_vis = if visibility.is_private()
        || matches!(
            status,
            FabushiShopGoodsStatus::Draft | FabushiShopGoodsStatus::OffShelf
        ) {
        gpui_telegram_proto::ContentVisibility::Private
    } else {
        gpui_telegram_proto::ContentVisibility::Public
    };

    let mut urls = Vec::new();
    if let Some(ref c) = cover_image_url {
        urls.push(c.clone());
    }
    for u in &images {
        if !urls.contains(u) {
            urls.push(u.clone());
        }
    }
    let submission = fabushi_harness::moderation::ModerationSubmission {
        domain: gpui_telegram_proto::ModerationContentDomain::Product,
        target_id: format!("fgoods_pending_{}", auth.user_id.0),
        visibility: effective_mod_vis,
        author_user_id: Some(seller.owner_user_id),
        title: title.clone(),
        summary_or_body: description.clone(),
        urls,
        artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
            name: "shop_goods_listing.json".to_string(),
            content: serde_json::json!({
                "seller_name": seller.seller_name,
                "price_cents": req.price_cents,
                "currency": currency,
                "stock": req.stock,
                "category": category,
                "status": status.as_str(),
            })
            .to_string(),
        }],
        metadata_json: Some(serde_json::json!({
            "category": category,
            "price_cents": req.price_cents,
            "currency": currency,
        })),
    };

    let mod_outcome = match crate::routes::moderation::moderate_public_content(
        &state,
        auth.user_id,
        &submission,
    )
    .await
    {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let verdict = mod_outcome.verdict();
    let input = NewShopGoodsInput {
        owner_user_id: seller.owner_user_id,
        seller_actor_id: seller.seller_actor_id,
        seller_kind: seller.seller_kind,
        seller_bot_id: seller.seller_bot_id,
        seller_name: seller.seller_name,
        seller_avatar_url: seller.seller_avatar_url,
        title,
        description,
        price_cents: req.price_cents,
        currency,
        stock: req.stock,
        status,
        category,
        cover_image_url,
        images,
        visibility,
        moderation_status: verdict.outcome.as_str().to_string(),
        moderation_summary: Some(mod_outcome.summary_text()),
        moderation_model: Some(verdict.model_id.clone()),
        moderation_sha256: Some(verdict.content_sha256.clone()),
    };

    match state.db.create_shop_goods(&input) {
        Ok(goods) => (
            StatusCode::CREATED,
            Json(ShopGoodsMutationResponse { goods }),
        )
            .into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `PUT /api/v1/fabushi/shop/goods/{id}`
async fn shop_goods_update(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(goods_id): Path<String>,
    Json(req): Json<UpdateShopGoodsRequest>,
) -> Response {
    let gid = goods_id.trim();
    if gid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_goods_id",
            "Goods id cannot be empty",
        );
    }

    let title = match req.title.as_deref() {
        Some(raw) => match validate_title(raw) {
            Ok(t) => Some(t),
            Err(resp) => return resp,
        },
        None => None,
    };
    let description = match req.description.as_deref() {
        Some(raw) => match validate_description(raw) {
            Ok(d) => Some(d),
            Err(resp) => return resp,
        },
        None => None,
    };
    if let Some(price) = req.price_cents {
        if let Err(resp) = validate_price_cents(price) {
            return resp;
        }
    }
    if let Some(stock) = req.stock {
        if let Err(resp) = validate_stock(stock) {
            return resp;
        }
    }
    let currency = match req.currency.as_deref() {
        Some(raw) => match validate_currency(raw) {
            Ok(c) => Some(c),
            Err(resp) => return resp,
        },
        None => None,
    };
    let category = match req.category.as_deref() {
        Some(raw) => match validate_category(Some(raw)) {
            Ok(c) => Some(c),
            Err(resp) => return resp,
        },
        None => None,
    };
    let images = match req.images.as_deref() {
        Some(raw_imgs) => match validate_images_list(&state, auth.user_id, raw_imgs) {
            Ok(imgs) => Some(imgs),
            Err(resp) => return resp,
        },
        None => None,
    };
    let cover_image_url = match req.cover_image_url.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(None),
        Some(raw) => {
            match validate_optional_image_url(&state, auth.user_id, Some(raw), "cover_image_url") {
                Ok(url) => Some(url),
                Err(resp) => return resp,
            }
        }
        None => None,
    };

    let existing = match state.db.get_shop_goods(gid) {
        Ok(Some(g)) => g,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "not_found", "Shop goods not found"),
        Err(err) => return map_telegram_err(err),
    };
    if existing.owner_user_id != auth.user_id.0 as i64 {
        return err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only the goods owner can update this listing",
        );
    }

    let next_visibility = req.visibility.unwrap_or(existing.visibility);
    let next_status = req.status.unwrap_or(existing.status);
    let next_title = title.clone().unwrap_or_else(|| existing.title.clone());
    let next_desc = description
        .clone()
        .unwrap_or_else(|| existing.description.clone());
    let next_price = req.price_cents.unwrap_or(existing.price_cents);
    let next_currency = currency
        .clone()
        .unwrap_or_else(|| existing.currency.clone());
    let next_category = category
        .clone()
        .unwrap_or_else(|| existing.category.clone());
    let next_images = images.clone().unwrap_or_else(|| existing.images.clone());
    let next_cover = match &cover_image_url {
        Some(c) => c.clone(),
        None => existing.cover_image_url.clone(),
    };

    let needs_public_review = next_visibility.is_public()
        && !matches!(
            next_status,
            FabushiShopGoodsStatus::Draft | FabushiShopGoodsStatus::OffShelf
        )
        && (title.is_some()
            || description.is_some()
            || req.price_cents.is_some()
            || images.is_some()
            || cover_image_url.is_some()
            || req.visibility == Some(gpui_telegram_proto::ContentVisibility::Public)
            || existing.visibility.is_private()
            || matches!(
                existing.status,
                FabushiShopGoodsStatus::Draft | FabushiShopGoodsStatus::OffShelf
            ));

    let (mod_status, mod_summary, mod_model, mod_sha) = if next_visibility.is_private()
        || matches!(
            next_status,
            FabushiShopGoodsStatus::Draft | FabushiShopGoodsStatus::OffShelf
        ) {
        (Some("private_exempt".to_string()), None, None, None)
    } else if needs_public_review {
        let mut urls = Vec::new();
        if let Some(ref c) = next_cover {
            urls.push(c.clone());
        }
        for u in &next_images {
            if !urls.contains(u) {
                urls.push(u.clone());
            }
        }
        let submission = fabushi_harness::moderation::ModerationSubmission {
            domain: gpui_telegram_proto::ModerationContentDomain::Product,
            target_id: gid.to_string(),
            visibility: gpui_telegram_proto::ContentVisibility::Public,
            author_user_id: Some(existing.owner_user_id),
            title: next_title,
            summary_or_body: next_desc,
            urls,
            artifacts: vec![fabushi_harness::moderation::ModerationArtifactField {
                name: "shop_goods_listing.json".to_string(),
                content: serde_json::json!({
                    "price_cents": next_price,
                    "currency": next_currency,
                    "category": next_category,
                    "status": next_status.as_str(),
                })
                .to_string(),
            }],
            metadata_json: None,
        };
        let mod_outcome = match crate::routes::moderation::moderate_public_content(
            &state,
            auth.user_id,
            &submission,
        )
        .await
        {
            Ok(o) => o,
            Err(resp) => return resp,
        };
        let v = mod_outcome.verdict();
        (
            Some(v.outcome.as_str().to_string()),
            Some(Some(mod_outcome.summary_text())),
            Some(Some(v.model_id.clone())),
            Some(Some(v.content_sha256.clone())),
        )
    } else {
        (None, None, None, None)
    };

    let patch = ShopGoodsPatchInput {
        title,
        description,
        price_cents: req.price_cents,
        currency,
        stock: req.stock,
        status: req.status,
        category,
        cover_image_url,
        images,
        visibility: req.visibility,
        moderation_status: mod_status,
        moderation_summary: mod_summary,
        moderation_model: mod_model,
        moderation_sha256: mod_sha,
    };

    match state
        .db
        .update_shop_goods(gid, auth.user_id.0 as i64, &patch)
    {
        Ok(goods) => Json(ShopGoodsMutationResponse { goods }).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

/// `DELETE /api/v1/fabushi/shop/goods/{id}`
async fn shop_goods_delete(
    State(state): State<Arc<AppState>>,
    auth: AuthBearer,
    Path(goods_id): Path<String>,
) -> Response {
    let gid = goods_id.trim().to_string();
    if gid.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_goods_id",
            "Goods id cannot be empty",
        );
    }
    match state.db.soft_delete_shop_goods(&gid, auth.user_id.0 as i64) {
        Ok(deleted) => Json(DeleteShopGoodsResponse { id: gid, deleted }).into_response(),
        Err(err) => map_telegram_err(err),
    }
}

fn validate_title(raw: &str) -> Result<String, Response> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "empty_title",
            "Goods title cannot be empty",
        ));
    }
    if trimmed.chars().count() > MAX_SHOP_GOODS_TITLE_CHARS {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "title_too_long",
            &format!(
                "Goods title exceeds maximum length of {MAX_SHOP_GOODS_TITLE_CHARS} characters"
            ),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_description(raw: &str) -> Result<String, Response> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_SHOP_GOODS_DESCRIPTION_CHARS {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "description_too_long",
            &format!(
                "Goods description exceeds maximum length of {MAX_SHOP_GOODS_DESCRIPTION_CHARS} characters"
            ),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_price_cents(price_cents: i64) -> Result<(), Response> {
    if !(0..=MAX_SHOP_GOODS_PRICE_CENTS).contains(&price_cents) {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_price",
            &format!("price_cents must be between 0 and {MAX_SHOP_GOODS_PRICE_CENTS}"),
        ));
    }
    Ok(())
}

fn validate_stock(stock: i64) -> Result<(), Response> {
    if !(0..=MAX_GOODS_STOCK).contains(&stock) {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_stock",
            &format!("stock must be between 0 and {MAX_GOODS_STOCK}"),
        ));
    }
    Ok(())
}

fn validate_currency(raw: &str) -> Result<String, Response> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_SHOP_CURRENCY.to_string());
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper.len() != 3 || !upper.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_currency",
            "currency must be a 3-letter ISO currency code (e.g. CNY, USD)",
        ));
    }
    Ok(upper)
}

fn validate_category(raw: Option<&str>) -> Result<String, Response> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DEFAULT_SHOP_GOODS_CATEGORY.to_string());
    };
    if trimmed.chars().count() > MAX_GOODS_CATEGORY_CHARS {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "category_too_long",
            &format!("category exceeds maximum length of {MAX_GOODS_CATEGORY_CHARS} characters"),
        ));
    }
    Ok(trimmed.to_lowercase())
}

fn validate_optional_image_url(
    state: &AppState,
    caller_uid: UserId,
    raw: Option<&str>,
    field_name: &str,
) -> Result<Option<String>, Response> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let validated = validate_goods_image_url(text).map_err(|reason| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_image_url",
            &format!("{field_name}: {reason}"),
        )
    })?;
    ensure_caller_can_reference_media(state, caller_uid, Some(&validated), field_name)?;
    Ok(Some(validated))
}

fn validate_images_list(
    state: &AppState,
    caller_uid: UserId,
    images: &[String],
) -> Result<Vec<String>, Response> {
    if images.len() > MAX_SHOP_GOODS_IMAGES {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "too_many_images",
            &format!("At most {MAX_SHOP_GOODS_IMAGES} images are allowed per goods listing"),
        ));
    }
    let mut out = Vec::with_capacity(images.len());
    for raw in images {
        let validated = validate_goods_image_url(raw).map_err(|reason| {
            err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_image_url",
                &format!("images: {reason}"),
            )
        })?;
        ensure_caller_can_reference_media(state, caller_uid, Some(&validated), "images")?;
        out.push(validated);
    }
    Ok(out)
}

fn ensure_caller_can_reference_media(
    state: &AppState,
    caller_uid: UserId,
    sanitized_url: Option<&str>,
    field_name: &str,
) -> Result<(), Response> {
    let Some(media_id) = sanitized_url.and_then(extract_server_media_id) else {
        return Ok(());
    };
    let allowed = state
        .db
        .user_can_access_media(caller_uid, media_id)
        .map_err(map_telegram_err)?;
    if !allowed {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            &format!("Caller cannot reference {field_name} media file"),
        ));
    }
    Ok(())
}

fn parse_requested_bot_id(raw: Option<&str>) -> Result<Option<i64>, Response> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let numeric = text.strip_prefix("bot:").unwrap_or(text).trim();
    match numeric.parse::<i64>() {
        Ok(id) if id > 0 => Ok(Some(id)),
        _ => Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_bot_id",
            "seller_bot_id must be a positive integer bot id",
        )),
    }
}

/// Resolves and verifies the acting Human or owned-Bot seller strictly from authenticated state.
fn resolve_verified_seller(
    state: &AppState,
    caller_uid: UserId,
    requested_kind: Option<&str>,
    requested_bot_id_raw: Option<&str>,
    fallback_name: Option<&str>,
    fallback_avatar_url: Option<&str>,
) -> Result<VerifiedShopSeller, Response> {
    let caller_i64 = caller_uid.0 as i64;
    let is_admin = caller_is_admin(state, caller_uid);
    let parsed_bot_id = parse_requested_bot_id(requested_bot_id_raw)?;
    let kind_wants_bot = requested_kind
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|k| k.eq_ignore_ascii_case("bot") || k.eq_ignore_ascii_case("agent"));

    if parsed_bot_id.is_some() || kind_wants_bot {
        let Some(bot_id) = parsed_bot_id else {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_bot_id",
                "A positive seller_bot_id is required when listing goods as a bot",
            ));
        };

        let is_official_default_bot = bot_id == OFFICIAL_DEFAULT_BOT_USER_ID;
        let actor_id = format!("bot:{bot_id}");
        let db_bot = state
            .db
            .get_bot_by_user_id(bot_id)
            .map_err(map_telegram_err)?;
        let runtime_bot = state.fabushi_bots.get_by_user_id(bot_id);
        let bot_user = state
            .db
            .get_user(UserId(bot_id as u64))
            .map_err(map_telegram_err)?;

        if let Some(ref rec) = db_bot {
            if rec.owner_user_id != caller_i64 && !is_admin && !is_official_default_bot {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Caller does not own this bot",
                ));
            }
            let rt_prof = runtime_bot.as_ref().map(|inst| inst.profile());
            let seller_name = first_non_empty(&[
                Some(rec.display_name.as_str()),
                rt_prof.as_ref().map(|p| p.name.as_str()),
                bot_user.as_ref().map(|u| u.first_name.as_str()),
                Some(rec.username.as_str()),
                fallback_name,
            ])
            .map(|s| s.chars().take(MAX_SELLER_NAME_CHARS).collect())
            .unwrap_or_else(|| {
                if is_official_default_bot {
                    "Fabushi AI".to_string()
                } else {
                    format!("Bot {bot_id}")
                }
            });
            let user_photo_url = bot_user
                .as_ref()
                .and_then(|u| u.profile_photo_file_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|fid| format!("/api/v1/media/{fid}"));
            let seller_avatar_url = match user_photo_url {
                Some(url) => Some(url),
                None => validate_optional_image_url(
                    state,
                    caller_uid,
                    fallback_avatar_url,
                    "seller_avatar_url",
                )?,
            };
            return Ok(VerifiedShopSeller {
                owner_user_id: caller_i64,
                seller_actor_id: actor_id,
                seller_kind: "bot".to_string(),
                seller_bot_id: Some(bot_id.to_string()),
                seller_name,
                seller_avatar_url,
            });
        }

        if let Some(ref inst) = runtime_bot {
            if inst.settings().owner_user_id != caller_i64 && !is_admin && !is_official_default_bot
            {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "Caller does not own this bot",
                ));
            }
            let prof = inst.profile();
            let seller_name = first_non_empty(&[Some(prof.name.as_str()), fallback_name])
                .map(|s| s.chars().take(MAX_SELLER_NAME_CHARS).collect())
                .unwrap_or_else(|| {
                    if is_official_default_bot {
                        "Fabushi AI".to_string()
                    } else {
                        format!("Bot {bot_id}")
                    }
                });
            let seller_avatar_url = validate_optional_image_url(
                state,
                caller_uid,
                fallback_avatar_url,
                "seller_avatar_url",
            )?;
            return Ok(VerifiedShopSeller {
                owner_user_id: caller_i64,
                seller_actor_id: actor_id,
                seller_kind: "bot".to_string(),
                seller_bot_id: Some(bot_id.to_string()),
                seller_name,
                seller_avatar_url,
            });
        }

        // Unregistered desktop-local bot: block system bots, human user IDs, and bot actors owned by others.
        let is_restricted_system_bot = bot_id == BOTFATHER_USER_ID as i64
            || ((777_000..778_000).contains(&bot_id) && !is_official_default_bot);
        if is_restricted_system_bot && !is_admin {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Cannot impersonate an official system bot",
            ));
        }
        if bot_user.as_ref().is_some_and(|u| !u.is_bot) {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Target id belongs to a human account, not a caller-owned bot",
            ));
        }
        if !is_official_default_bot {
            if let Some(existing_owner) = state
                .db
                .get_shop_seller_owner(&actor_id)
                .map_err(map_telegram_err)?
                .or(state
                    .db
                    .get_moment_actor_owner(&actor_id)
                    .map_err(map_telegram_err)?)
            {
                if existing_owner != caller_i64 && !is_admin {
                    return Err(err_resp(
                        StatusCode::FORBIDDEN,
                        "forbidden",
                        "This bot seller_actor_id is owned by another user",
                    ));
                }
            }
        }

        let saved_profile = state
            .db
            .get_moment_profile_for_viewer(&actor_id, caller_i64)
            .map_err(map_telegram_err)?;
        let seller_name = first_non_empty(&[
            fallback_name,
            saved_profile.as_ref().map(|p| p.display_name.as_str()),
            bot_user.as_ref().map(|u| u.first_name.as_str()),
        ])
        .map(|s| s.chars().take(MAX_SELLER_NAME_CHARS).collect())
        .unwrap_or_else(|| {
            if is_official_default_bot {
                "Fabushi AI".to_string()
            } else {
                format!("Bot {bot_id}")
            }
        });
        let user_photo_url = bot_user
            .as_ref()
            .and_then(|u| u.profile_photo_file_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|fid| format!("/api/v1/media/{fid}"));
        let seller_avatar_url = match validate_optional_image_url(
            state,
            caller_uid,
            fallback_avatar_url,
            "seller_avatar_url",
        )? {
            Some(url) => Some(url),
            None => user_photo_url.or_else(|| saved_profile.and_then(|p| p.avatar_url)),
        };

        return Ok(VerifiedShopSeller {
            owner_user_id: caller_i64,
            seller_actor_id: actor_id,
            seller_kind: "bot".to_string(),
            seller_bot_id: Some(bot_id.to_string()),
            seller_name,
            seller_avatar_url,
        });
    }

    // Human seller: ALWAYS derive identity strictly from authenticated user record.
    let actor_id = format!("user:{}", caller_uid.0);
    let user_rec = state.db.get_user(caller_uid).map_err(map_telegram_err)?;
    let saved_profile = state
        .db
        .get_moment_profile(&actor_id)
        .map_err(map_telegram_err)?;

    let seller_name = user_rec
        .as_ref()
        .and_then(format_user_display_name)
        .or_else(|| {
            saved_profile
                .as_ref()
                .map(|p| p.display_name.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| format!("User {}", caller_uid.0));

    let seller_avatar_url = user_rec
        .as_ref()
        .and_then(|u| u.profile_photo_file_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|fid| format!("/api/v1/media/{fid}"))
        .or_else(|| saved_profile.and_then(|p| p.avatar_url));

    Ok(VerifiedShopSeller {
        owner_user_id: caller_i64,
        seller_actor_id: actor_id,
        seller_kind: "human".to_string(),
        seller_bot_id: None,
        seller_name,
        seller_avatar_url,
    })
}

fn format_user_display_name(u: &crate::db::schema::UserRecord) -> Option<String> {
    let first = u.first_name.trim();
    let last = u.last_name.as_deref().map(str::trim).unwrap_or_default();
    let combined = match (first.is_empty(), last.is_empty()) {
        (false, false) => format!("{first} {last}"),
        (false, true) => first.to_string(),
        (true, false) => last.to_string(),
        (true, true) => String::new(),
    };
    if !combined.is_empty() {
        return Some(combined);
    }
    u.username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn first_non_empty(candidates: &[Option<&str>]) -> Option<String> {
    for candidate in candidates {
        if let Some(trimmed) = candidate.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(trimmed.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, header};
    use chrono::Utc;
    use tower::ServiceExt;

    use crate::config::ServerConfig;
    use crate::db::schema::UserRecord;

    fn test_state() -> Arc<AppState> {
        let mut cfg = ServerConfig::default();
        cfg.rate_limit_rps = 0;
        cfg.rate_limit_burst = 0;
        Arc::new(AppState::new(cfg))
    }

    fn seed_user(
        state: &AppState,
        user_id: u64,
        username: &str,
        first_name: &str,
        is_support: bool,
    ) -> String {
        let now_ms = Utc::now().timestamp_millis();
        state
            .db
            .create_user(&UserRecord {
                user_id: UserId(user_id),
                username: Some(username.to_string()),
                phone: None,
                first_name: first_name.to_string(),
                last_name: None,
                bio: None,
                password_hash: Some("hash".to_string()),
                is_bot: false,
                is_verified: true,
                is_support,
                is_scam: false,
                is_fake: false,
                profile_photo_file_id: Some(format!("photo_{user_id}")),
                account_generation: 1,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .expect("seed user");
        let (_, token) = state
            .session_store
            .issue_session(user_id, "test-dev", "gpui_desktop", "2.8.0", 1, 3600)
            .expect("issue session");
        token
    }

    async fn read_json<T: serde::de::DeserializeOwned>(resp: Response) -> T {
        let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
            .await
            .expect("read body");
        serde_json::from_slice(&bytes).expect("parse json response")
    }

    #[tokio::test]
    async fn shop_routes_require_auth_bearer() {
        let state = test_state();
        let app = router().with_state(state);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/shop/goods")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/shop/goods")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"title":"Sticker","price_cents":100}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn shop_routes_human_crud_blocks_spoofing_ssrf_and_invalid_fields() {
        let state = test_state();
        let alice_token = seed_user(&state, 8101, "alice_shop", "Alice Shop", false);
        let bob_token = seed_user(&state, 8102, "bob_shop", "Bob Shop", false);
        let app = router().with_state(Arc::clone(&state));

        // 1. Human seller identity cannot be spoofed.
        let create_body = serde_json::to_vec(&CreateShopGoodsRequest {
            seller_kind: Some("human".to_string()),
            seller_bot_id: None,
            seller_name: Some("Spoofed Store".to_string()),
            seller_avatar_url: Some("https://evil.example/fake.png".to_string()),
            title: "Fabushi Artisan Tea Set".to_string(),
            description: "Handcrafted ceramic teapot.".to_string(),
            price_cents: 12900,
            currency: "cny".to_string(),
            stock: 15,
            status: Some(FabushiShopGoodsStatus::OnSale),
            category: Some("Lifestyle".to_string()),
            cover_image_url: Some("https://cdn.example.com/tea.png".to_string()),
            images: vec!["https://cdn.example.com/tea.png".to_string()],
            visibility: gpui_telegram_proto::ContentVisibility::Public,
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/shop/goods")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(create_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let created: ShopGoodsMutationResponse = read_json(resp).await;
        assert_eq!(created.goods.owner_user_id, 8101);
        assert_eq!(created.goods.seller_actor_id, "user:8101");
        assert_eq!(created.goods.seller_kind, "human");
        assert_eq!(created.goods.seller_name, "Alice Shop");
        assert_eq!(
            created.goods.seller_avatar_url.as_deref(),
            Some("/api/v1/media/photo_8101")
        );
        assert_eq!(created.goods.currency, "CNY");
        assert_eq!(created.goods.category, "lifestyle");

        let gid = created.goods.id.clone();

        // 2. GET single + GET list with search/category filter.
        let get_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/v1/fabushi/shop/goods/{gid}"))
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_resp.status(), StatusCode::OK);
        let fetched: ShopGoodsMutationResponse = read_json(get_resp).await;
        assert_eq!(fetched.goods.id, gid);

        let list_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/fabushi/shop/goods?status=on_sale&category=lifestyle&q=tea")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let listed: ShopGoodsListResponse = read_json(list_resp).await;
        assert_eq!(listed.total, 1);
        assert_eq!(listed.goods[0].id, gid);

        // 3. Bob CANNOT update or delete Alice's goods (403 Forbidden).
        let bob_upd = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/v1/fabushi/shop/goods/{gid}"))
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"price_cents":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_upd.status(), StatusCode::FORBIDDEN);

        let bob_del = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/fabushi/shop/goods/{gid}"))
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bob_del.status(), StatusCode::FORBIDDEN);

        // 4. Alice updates and soft-deletes her own goods.
        let alice_upd = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/v1/fabushi/shop/goods/{gid}"))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"price_cents":9900,"status":"off_shelf"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(alice_upd.status(), StatusCode::OK);
        let updated: ShopGoodsMutationResponse = read_json(alice_upd).await;
        assert_eq!(updated.goods.price_cents, 9900);
        assert_eq!(updated.goods.status, FabushiShopGoodsStatus::OffShelf);

        let alice_del = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/fabushi/shop/goods/{gid}"))
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(alice_del.status(), StatusCode::OK);
        let deleted: DeleteShopGoodsResponse = read_json(alice_del).await;
        assert!(deleted.deleted);
        assert_eq!(deleted.id, gid);

        // 5. Validation & SSRF rejections.
        for bad_json in [
            r#"{"title":"   ","price_cents":100}"#,
            r#"{"title":"Negative price","price_cents":-1}"#,
            r#"{"title":"Negative stock","price_cents":100,"stock":-5}"#,
            r#"{"title":"SSRF loopback","price_cents":100,"cover_image_url":"http://127.0.0.1:8080/a.png"}"#,
            r#"{"title":"JS scheme","price_cents":100,"images":["javascript:alert(1)"]}"#,
            r#"{"title":"Too many images","price_cents":100,"images":["https://a.example/1.png","https://a.example/2.png","https://a.example/3.png","https://a.example/4.png","https://a.example/5.png","https://a.example/6.png","https://a.example/7.png","https://a.example/8.png","https://a.example/9.png","https://a.example/10.png"]}"#,
        ] {
            let bad_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/v1/fabushi/shop/goods")
                        .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(bad_json))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                bad_resp.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 for payload: {bad_json}"
            );
        }
    }

    #[tokio::test]
    async fn shop_routes_enforce_bot_ownership_and_media_acl() {
        let state = test_state();
        let alice_token = seed_user(&state, 8201, "alice_botshop", "Alice", false);
        let bob_token = seed_user(&state, 8202, "bob_botshop", "Bob", false);

        let alice_bot = state
            .db
            .create_registered_bot_with_options(
                8201,
                "alice_shop_bot",
                "Alice Store Bot",
                "Runs Alice's storefront",
                "Shopkeeper",
                "",
                "default",
                "",
                "",
                "[]",
                false,
                false,
                false,
            )
            .expect("create alice bot");

        // Upload a private media file owned by Alice.
        let now_ms = Utc::now().timestamp_millis();
        state
            .db
            .save_media_file(
                &crate::db::social_store::MediaMetadataDto {
                    media_id: "alice_shop_secret".to_string(),
                    filename: "secret.png".to_string(),
                    mime_type: "image/png".to_string(),
                    size_bytes: 32,
                    sha256: "alice_shop_secret".to_string(),
                    width: Some(100),
                    height: Some(100),
                    duration_seconds: None,
                    waveform: None,
                    thumbnail_data_url: None,
                    is_voice: false,
                    is_video_note: false,
                    created_at_ms: now_ms,
                },
                UserId(8201),
                None,
            )
            .expect("save alice private media");

        let app = router().with_state(Arc::clone(&state));

        // Bob cannot impersonate Alice's bot.
        let hijack_body = serde_json::to_vec(&CreateShopGoodsRequest {
            seller_kind: Some("bot".to_string()),
            seller_bot_id: Some(alice_bot.bot_user_id.to_string()),
            title: "Hijacked Item".to_string(),
            price_cents: 500,
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/shop/goods")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(hijack_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Bob cannot attach Alice's private media file.
        let launder_body = serde_json::to_vec(&CreateShopGoodsRequest {
            title: "Laundered Cover".to_string(),
            price_cents: 500,
            cover_image_url: Some("/api/v1/media/alice_shop_secret".to_string()),
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/shop/goods")
                    .header(header::AUTHORIZATION, format!("Bearer {bob_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(launder_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Alice succeeds creating goods as her owned bot with her own media file.
        let ok_body = serde_json::to_vec(&CreateShopGoodsRequest {
            seller_kind: Some("bot".to_string()),
            seller_bot_id: Some(alice_bot.bot_user_id.to_string()),
            title: "Bot Curated Coffee Beans".to_string(),
            price_cents: 4800,
            stock: 10,
            cover_image_url: Some("/api/v1/media/alice_shop_secret".to_string()),
            ..Default::default()
        })
        .unwrap();
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/fabushi/shop/goods")
                    .header(header::AUTHORIZATION, format!("Bearer {alice_token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(ok_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let created: ShopGoodsMutationResponse = read_json(resp).await;
        assert_eq!(
            created.goods.seller_actor_id,
            format!("bot:{}", alice_bot.bot_user_id)
        );
        assert_eq!(created.goods.seller_kind, "bot");
        assert_eq!(created.goods.seller_name, "Alice Store Bot");
        assert_eq!(
            created.goods.cover_image_url.as_deref(),
            Some("/api/v1/media/alice_shop_secret")
        );
    }
}
