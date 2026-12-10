//! SQLite persistence for Fabushi Shop / Goods ("商品" / `/api/v1/fabushi/shop/*`).
//!
//! Migration V63 creates `fabushi_shop_goods` for Human + Bot storefronts with
//! owner-scoped mutation enforcement, soft-delete, and indexed listing queries.

use chrono::Utc;
use gpui_telegram_core::error::{Result, TelegramError};
use gpui_telegram_proto::fabushi_shop_contracts::{
    DEFAULT_SHOP_CURRENCY, DEFAULT_SHOP_GOODS_CATEGORY, DEFAULT_SHOP_SELLER_KIND,
    FabushiShopGoodsDto, FabushiShopGoodsStatus, ShopGoodsListQuery,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use uuid::Uuid;

use crate::db::{ServerDatabase, SqliteResultExt};

/// Default page size for `GET /api/v1/fabushi/shop/goods`.
pub const DEFAULT_SHOP_GOODS_LIMIT: usize = 50;
/// Maximum page size for `GET /api/v1/fabushi/shop/goods`.
pub const MAX_SHOP_GOODS_LIMIT: usize = 200;

/// Additive SQLite migration V63 creating `fabushi_shop_goods` and its query indexes.
pub const MIGRATION_V63_FABUSHI_SHOP: &str = r#"
CREATE TABLE IF NOT EXISTS fabushi_shop_goods (
    id TEXT PRIMARY KEY,
    owner_user_id INTEGER NOT NULL,
    seller_actor_id TEXT NOT NULL,
    seller_kind TEXT NOT NULL DEFAULT 'human',
    seller_bot_id TEXT,
    seller_name TEXT NOT NULL DEFAULT '',
    seller_avatar_url TEXT,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    price_cents INTEGER NOT NULL DEFAULT 0,
    currency TEXT NOT NULL DEFAULT 'CNY',
    stock INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'on_sale',
    category TEXT NOT NULL DEFAULT 'general',
    cover_image_url TEXT,
    images_json TEXT NOT NULL DEFAULT '[]',
    sales_count INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_fabushi_shop_goods_owner_deleted_updated
    ON fabushi_shop_goods(owner_user_id, deleted_at_ms, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_fabushi_shop_goods_status_deleted_updated
    ON fabushi_shop_goods(status, deleted_at_ms, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_fabushi_shop_goods_seller_deleted_updated
    ON fabushi_shop_goods(seller_actor_id, deleted_at_ms, updated_at_ms DESC);
"#;

/// Sanitized input for inserting a new Fabushi Shop goods listing.
#[derive(Debug, Clone)]
pub struct NewShopGoodsInput {
    pub owner_user_id: i64,
    pub seller_actor_id: String,
    pub seller_kind: String,
    pub seller_bot_id: Option<String>,
    pub seller_name: String,
    pub seller_avatar_url: Option<String>,
    pub title: String,
    pub description: String,
    pub price_cents: i64,
    pub currency: String,
    pub stock: i64,
    pub status: FabushiShopGoodsStatus,
    pub category: String,
    pub cover_image_url: Option<String>,
    pub images: Vec<String>,
    pub visibility: gpui_telegram_proto::ContentVisibility,
    pub moderation_status: String,
    pub moderation_summary: Option<String>,
    pub moderation_model: Option<String>,
    pub moderation_sha256: Option<String>,
}

/// Sanitized partial update payload for modifying an existing Fabushi Shop goods listing.
#[derive(Debug, Clone, Default)]
pub struct ShopGoodsPatchInput {
    pub title: Option<String>,
    pub description: Option<String>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub stock: Option<i64>,
    pub status: Option<FabushiShopGoodsStatus>,
    pub category: Option<String>,
    /// `None` keeps existing; `Some(None)` clears cover image; `Some(Some(url))` replaces it.
    pub cover_image_url: Option<Option<String>>,
    pub images: Option<Vec<String>>,
    pub visibility: Option<gpui_telegram_proto::ContentVisibility>,
    pub moderation_status: Option<String>,
    pub moderation_summary: Option<Option<String>>,
    pub moderation_model: Option<Option<String>>,
    pub moderation_sha256: Option<Option<String>>,
}

const SHOP_GOODS_SELECT_COLS: &str = "id, owner_user_id, seller_actor_id, seller_kind, \
    seller_bot_id, seller_name, seller_avatar_url, title, description, price_cents, currency, \
    stock, status, category, cover_image_url, images_json, sales_count, created_at_ms, \
    updated_at_ms, visibility, moderation_status, moderation_summary";

fn row_to_shop_goods_dto(row: &rusqlite::Row<'_>) -> rusqlite::Result<FabushiShopGoodsDto> {
    let seller_kind_raw: String = row.get(3)?;
    let currency_raw: String = row.get(10)?;
    let status_raw: String = row.get(12)?;
    let category_raw: String = row.get(13)?;
    let images_json: String = row.get(15)?;
    let vis_raw: String = row.get(19)?;

    let seller_kind = if seller_kind_raw.trim().is_empty() {
        DEFAULT_SHOP_SELLER_KIND.to_string()
    } else {
        seller_kind_raw
    };
    let currency = if currency_raw.trim().is_empty() {
        DEFAULT_SHOP_CURRENCY.to_string()
    } else {
        currency_raw
    };
    let category = if category_raw.trim().is_empty() {
        DEFAULT_SHOP_GOODS_CATEGORY.to_string()
    } else {
        category_raw
    };
    let status = FabushiShopGoodsStatus::from_str_lenient(&status_raw)
        .unwrap_or(FabushiShopGoodsStatus::OnSale);
    let images: Vec<String> = serde_json::from_str(&images_json).unwrap_or_default();

    Ok(FabushiShopGoodsDto {
        id: row.get(0)?,
        owner_user_id: row.get(1)?,
        seller_actor_id: row.get(2)?,
        seller_kind,
        seller_bot_id: row.get(4)?,
        seller_name: row.get(5)?,
        seller_avatar_url: row.get(6)?,
        title: row.get(7)?,
        description: row.get(8)?,
        price_cents: row.get(9)?,
        currency,
        stock: row.get(11)?,
        status,
        category,
        cover_image_url: row.get(14)?,
        images,
        sales_count: row.get(16)?,
        created_at_ms: row.get(17)?,
        updated_at_ms: row.get(18)?,
        visibility: gpui_telegram_proto::ContentVisibility::parse(&vis_raw)
            .unwrap_or(gpui_telegram_proto::ContentVisibility::Public),
        moderation_status: row.get(20)?,
        moderation_summary: row.get(21)?,
    })
}

fn fetch_active_goods_conn(
    conn: &Connection,
    goods_id: &str,
) -> Result<Option<FabushiShopGoodsDto>> {
    let sql = format!(
        "SELECT {SHOP_GOODS_SELECT_COLS}
         FROM fabushi_shop_goods
         WHERE id = ?1 AND deleted_at_ms IS NULL"
    );
    conn.query_row(&sql, params![goods_id], row_to_shop_goods_dto)
        .optional()
        .map_db()
}

impl ServerDatabase {
    /// Creates a new Fabushi Shop goods listing and returns the persisted DTO.
    pub fn create_shop_goods(&self, input: &NewShopGoodsInput) -> Result<FabushiShopGoodsDto> {
        let now_ms = Utc::now().timestamp_millis();
        let goods_id = format!("fgoods_{}", Uuid::new_v4().simple());
        let seller_kind = {
            let trimmed = input.seller_kind.trim();
            if trimmed.is_empty() {
                DEFAULT_SHOP_SELLER_KIND.to_string()
            } else {
                trimmed.to_ascii_lowercase()
            }
        };
        let currency = {
            let trimmed = input.currency.trim();
            if trimmed.is_empty() {
                DEFAULT_SHOP_CURRENCY.to_string()
            } else {
                trimmed.to_ascii_uppercase()
            }
        };
        let category = {
            let trimmed = input.category.trim();
            if trimmed.is_empty() {
                DEFAULT_SHOP_GOODS_CATEGORY.to_string()
            } else {
                trimmed.to_lowercase()
            }
        };
        let cover_image_url = input
            .cover_image_url
            .clone()
            .or_else(|| input.images.first().cloned());
        let images_json = serde_json::to_string(&input.images).map_err(|e| {
            TelegramError::Database(format!("Failed to serialize shop goods images: {e}"))
        })?;

        self.pool.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO fabushi_shop_goods (
                    id, owner_user_id, seller_actor_id, seller_kind, seller_bot_id,
                    seller_name, seller_avatar_url, title, description, price_cents,
                    currency, stock, status, category, cover_image_url, images_json,
                    sales_count, created_at_ms, updated_at_ms, deleted_at_ms,
                    visibility, moderation_status, moderation_summary, moderation_model, moderation_sha256
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    ?6, ?7, ?8, ?9, ?10,
                    ?11, ?12, ?13, ?14, ?15, ?16,
                    0, ?17, ?17, NULL,
                    ?18, ?19, ?20, ?21, ?22
                 )",
                params![
                    goods_id,
                    input.owner_user_id,
                    input.seller_actor_id,
                    seller_kind,
                    input.seller_bot_id,
                    input.seller_name,
                    input.seller_avatar_url,
                    input.title,
                    input.description,
                    input.price_cents,
                    currency,
                    input.stock,
                    input.status.as_str(),
                    category,
                    cover_image_url,
                    images_json,
                    now_ms,
                    input.visibility.as_str(),
                    input.moderation_status,
                    input.moderation_summary,
                    input.moderation_model,
                    input.moderation_sha256,
                ],
            )
            .map_db()?;

            fetch_active_goods_conn(tx, &goods_id)?.ok_or_else(|| {
                TelegramError::Database("Failed to reload created shop goods".to_string())
            })
        })
    }

    /// Fetches a single active (non-deleted) Fabushi Shop goods listing by `goods_id`.
    pub fn get_shop_goods(&self, goods_id: &str) -> Result<Option<FabushiShopGoodsDto>> {
        let gid = goods_id.trim();
        if gid.is_empty() {
            return Ok(None);
        }
        self.pool
            .with_reader(|conn| fetch_active_goods_conn(conn, gid))
    }

    /// Fetches a single shop goods item respecting private/draft/taken-down owner isolation.
    pub fn get_shop_goods_for_viewer(
        &self,
        goods_id: &str,
        viewer_user_id: i64,
    ) -> Result<Option<FabushiShopGoodsDto>> {
        let Some(dto) = self.get_shop_goods(goods_id)? else {
            return Ok(None);
        };
        let is_owner = viewer_user_id > 0 && dto.owner_user_id == viewer_user_id;
        let is_public_live = dto.visibility == gpui_telegram_proto::ContentVisibility::Public
            && !matches!(
                dto.status,
                FabushiShopGoodsStatus::Draft | FabushiShopGoodsStatus::OffShelf
            )
            && dto.moderation_status.as_deref() != Some("taken_down");
        if is_owner || is_public_live {
            Ok(Some(dto))
        } else {
            Ok(None)
        }
    }

    /// Lists active Fabushi Shop goods matching `query`, returning `(page_items, total_matches)`.
    pub fn list_shop_goods(
        &self,
        query: &ShopGoodsListQuery,
    ) -> Result<(Vec<FabushiShopGoodsDto>, usize)> {
        self.list_shop_goods_for_viewer(query, 0)
    }

    /// Lists active Fabushi Shop goods visible to `viewer_user_id`, strictly hiding `private`,
    /// `draft`, `off_shelf`, and `taken_down` items from non-owners.
    pub fn list_shop_goods_for_viewer(
        &self,
        query: &ShopGoodsListQuery,
        viewer_user_id: i64,
    ) -> Result<(Vec<FabushiShopGoodsDto>, usize)> {
        if query.q.as_deref().is_some_and(|s| s.contains('\0')) {
            return Ok((Vec::new(), 0));
        }

        let limit = query
            .limit
            .unwrap_or(DEFAULT_SHOP_GOODS_LIMIT)
            .clamp(1, MAX_SHOP_GOODS_LIMIT);
        let offset = query.offset.unwrap_or(0);
        let sql_limit = i64::try_from(limit).unwrap_or(DEFAULT_SHOP_GOODS_LIMIT as i64);
        let sql_offset = i64::try_from(offset).unwrap_or(i64::MAX);

        let mut clauses = vec![
            "deleted_at_ms IS NULL".to_string(),
            "moderation_status != 'taken_down'".to_string(),
        ];
        let mut filter_bound: Vec<SqlValue> = Vec::new();

        if viewer_user_id > 0 {
            filter_bound.push(SqlValue::Integer(viewer_user_id));
            let vidx = filter_bound.len();
            clauses.push(format!(
                "((visibility != 'private' AND status NOT IN ('draft', 'off_shelf')) OR owner_user_id = ?{vidx})"
            ));
        } else {
            clauses.push("visibility != 'private'".to_string());
            clauses.push("status NOT IN ('draft', 'off_shelf')".to_string());
        }

        if let Some(raw_status) = query
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let lower = raw_status.to_lowercase();
            if !matches!(lower.as_str(), "all" | "全部") {
                let canonical = FabushiShopGoodsStatus::from_str_lenient(&lower)
                    .map(|s| s.as_str().to_string())
                    .unwrap_or(lower);
                filter_bound.push(SqlValue::Text(canonical));
                clauses.push(format!("status = ?{}", filter_bound.len()));
            }
        }

        if let Some(raw_cat) = query
            .category
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let lower = raw_cat.to_lowercase();
            if !matches!(lower.as_str(), "all" | "全部") {
                filter_bound.push(SqlValue::Text(lower));
                clauses.push(format!("LOWER(category) = ?{}", filter_bound.len()));
            }
        }

        if let Some(seller_actor) = query
            .seller_actor_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            filter_bound.push(SqlValue::Text(seller_actor.to_string()));
            clauses.push(format!("seller_actor_id = ?{}", filter_bound.len()));
        }

        if let Some(seller_bot) = query
            .seller_bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let normalized_bot = seller_bot.strip_prefix("bot:").unwrap_or(seller_bot).trim();
            if !normalized_bot.is_empty() {
                filter_bound.push(SqlValue::Text(normalized_bot.to_string()));
                clauses.push(format!("seller_bot_id = ?{}", filter_bound.len()));
            }
        }

        if let Some(q_raw) = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            filter_bound.push(SqlValue::Text(q_raw.to_lowercase()));
            let idx = filter_bound.len();
            clauses.push(format!(
                "(INSTR(LOWER(title), ?{idx}) > 0 \
                  OR INSTR(LOWER(description), ?{idx}) > 0 \
                  OR INSTR(LOWER(category), ?{idx}) > 0 \
                  OR INSTR(LOWER(seller_name), ?{idx}) > 0)"
            ));
        }

        let where_clause = clauses.join(" AND ");
        let count_sql = format!("SELECT COUNT(*) FROM fabushi_shop_goods WHERE {where_clause}");

        let mut list_bound = filter_bound.clone();
        list_bound.push(SqlValue::Integer(sql_limit));
        let limit_idx = list_bound.len();
        list_bound.push(SqlValue::Integer(sql_offset));
        let offset_idx = list_bound.len();

        let list_sql = format!(
            "SELECT {SHOP_GOODS_SELECT_COLS}
             FROM fabushi_shop_goods
             WHERE {where_clause}
             ORDER BY updated_at_ms DESC, created_at_ms DESC, id DESC
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        self.pool.with_reader(|conn| {
            let total_i64: i64 = conn
                .query_row(&count_sql, params_from_iter(filter_bound.iter()), |r| {
                    r.get(0)
                })
                .map_db()?;
            let total = usize::try_from(total_i64.max(0)).unwrap_or(0);
            let mut stmt = conn.prepare(&list_sql).map_db()?;
            let rows = stmt
                .query_map(params_from_iter(list_bound.iter()), row_to_shop_goods_dto)
                .map_db()?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row.map_db()?);
            }
            Ok((items, total))
        })
    }

    /// Updates an existing active goods listing after enforcing `owner_user_id == caller_uid`.
    pub fn update_shop_goods(
        &self,
        goods_id: &str,
        caller_uid: i64,
        patch: &ShopGoodsPatchInput,
    ) -> Result<FabushiShopGoodsDto> {
        let gid = goods_id.trim();
        if gid.is_empty() {
            return Err(TelegramError::NotFound(
                "Shop goods listing not found".to_string(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();

        self.pool.with_transaction(|tx| {
            let Some(existing) = fetch_active_goods_conn(tx, gid)? else {
                return Err(TelegramError::NotFound(format!(
                    "Shop goods '{gid}' not found"
                )));
            };
            if existing.owner_user_id != caller_uid {
                return Err(TelegramError::PermissionDenied(
                    "Only the goods owner can update this listing".to_string(),
                ));
            }

            let next_title = patch.title.clone().unwrap_or(existing.title);
            let next_description = patch.description.clone().unwrap_or(existing.description);
            let next_price_cents = patch.price_cents.unwrap_or(existing.price_cents);
            let next_currency = match patch.currency.as_deref().map(str::trim) {
                Some(raw) if !raw.is_empty() => raw.to_ascii_uppercase(),
                _ => existing.currency,
            };
            let next_stock = patch.stock.unwrap_or(existing.stock);
            let next_status = patch.status.unwrap_or(existing.status);
            let next_category = match patch.category.as_deref().map(str::trim) {
                Some(raw) if !raw.is_empty() => raw.to_lowercase(),
                _ => existing.category,
            };
            let next_images = patch.images.clone().unwrap_or(existing.images);
            let next_cover = match &patch.cover_image_url {
                Some(explicit) => explicit.clone(),
                None => existing.cover_image_url,
            };
            let next_visibility = patch.visibility.unwrap_or(existing.visibility);
            let next_mod_status = patch
                .moderation_status
                .clone()
                .or(existing.moderation_status)
                .unwrap_or_else(|| "approved".to_string());
            let next_mod_summary = match &patch.moderation_summary {
                Some(explicit) => explicit.clone(),
                None => existing.moderation_summary,
            };
            let images_json = serde_json::to_string(&next_images).map_err(|e| {
                TelegramError::Database(format!("Failed to serialize shop goods images: {e}"))
            })?;
            let next_updated_ms = now_ms.max(existing.updated_at_ms);

            tx.execute(
                "UPDATE fabushi_shop_goods
                 SET title = ?2,
                     description = ?3,
                     price_cents = ?4,
                     currency = ?5,
                     stock = ?6,
                     status = ?7,
                     category = ?8,
                     cover_image_url = ?9,
                     images_json = ?10,
                     visibility = ?11,
                     moderation_status = ?12,
                     moderation_summary = ?13,
                     moderation_model = COALESCE(?14, moderation_model),
                     moderation_sha256 = COALESCE(?15, moderation_sha256),
                     updated_at_ms = ?16
                 WHERE id = ?1 AND owner_user_id = ?17 AND deleted_at_ms IS NULL",
                params![
                    gid,
                    next_title,
                    next_description,
                    next_price_cents,
                    next_currency,
                    next_stock,
                    next_status.as_str(),
                    next_category,
                    next_cover,
                    images_json,
                    next_visibility.as_str(),
                    next_mod_status,
                    next_mod_summary,
                    patch.moderation_model.as_ref().and_then(|o| o.as_deref()),
                    patch.moderation_sha256.as_ref().and_then(|o| o.as_deref()),
                    next_updated_ms,
                    caller_uid,
                ],
            )
            .map_db()?;

            fetch_active_goods_conn(tx, gid)?.ok_or_else(|| {
                TelegramError::Database("Failed to reload updated shop goods".to_string())
            })
        })
    }

    /// Soft-deletes a goods listing after enforcing `owner_user_id == caller_uid`.
    ///
    /// Returns `Ok(true)` when deleted, `Ok(false)` when not found or already deleted,
    /// and `Err(TelegramError::PermissionDenied)` when owned by another user.
    pub fn soft_delete_shop_goods(&self, goods_id: &str, caller_uid: i64) -> Result<bool> {
        let gid = goods_id.trim();
        if gid.is_empty() {
            return Ok(false);
        }
        let now_ms = Utc::now().timestamp_millis();

        self.pool.with_transaction(|tx| {
            let existing: Option<(i64, Option<i64>)> = tx
                .query_row(
                    "SELECT owner_user_id, deleted_at_ms FROM fabushi_shop_goods WHERE id = ?1",
                    params![gid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_db()?;
            let Some((owner_uid, deleted_at)) = existing else {
                return Ok(false);
            };
            if deleted_at.is_some() {
                return Ok(false);
            }
            if owner_uid != caller_uid {
                return Err(TelegramError::PermissionDenied(
                    "Only the goods owner can delete this listing".to_string(),
                ));
            }
            let affected = tx
                .execute(
                    "UPDATE fabushi_shop_goods
                     SET deleted_at_ms = ?1, updated_at_ms = ?1
                     WHERE id = ?2 AND owner_user_id = ?3 AND deleted_at_ms IS NULL",
                    params![now_ms, gid, caller_uid],
                )
                .map_db()?;
            Ok(affected > 0)
        })
    }

    /// Looks up the first recorded `owner_user_id` for a given `seller_actor_id` in
    /// `fabushi_shop_goods` to block cross-user hijacking of desktop-local bot storefronts.
    pub fn get_shop_seller_owner(&self, seller_actor_id: &str) -> Result<Option<i64>> {
        let sid = seller_actor_id.trim();
        if sid.is_empty() {
            return Ok(None);
        }
        self.pool.with_reader(|conn| {
            conn.query_row(
                "SELECT owner_user_id
                 FROM fabushi_shop_goods
                 WHERE seller_actor_id = ?1
                 ORDER BY created_at_ms ASC
                 LIMIT 1",
                params![sid],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_db()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_input(owner_user_id: i64, title: &str, category: &str) -> NewShopGoodsInput {
        NewShopGoodsInput {
            owner_user_id,
            seller_actor_id: format!("user:{owner_user_id}"),
            seller_kind: "human".to_string(),
            seller_bot_id: None,
            seller_name: format!("Seller {owner_user_id}"),
            seller_avatar_url: Some(format!("/api/v1/media/av_{owner_user_id}")),
            title: title.to_string(),
            description: format!("Detailed notes for {title}"),
            price_cents: 1990,
            currency: "CNY".to_string(),
            stock: 25,
            status: FabushiShopGoodsStatus::OnSale,
            category: category.to_string(),
            cover_image_url: Some("https://cdn.example.com/cover.png".to_string()),
            images: vec![
                "https://cdn.example.com/cover.png".to_string(),
                "https://cdn.example.com/detail.png".to_string(),
            ],
            visibility: gpui_telegram_proto::ContentVisibility::Public,
            moderation_status: "approved".to_string(),
            moderation_summary: None,
            moderation_model: None,
            moderation_sha256: None,
        }
    }

    #[test]
    fn v63_shop_migration_and_full_crud_with_filters() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");

        let (has_v62, has_v63, has_table): (bool, bool, bool) = db
            .pool
            .with_reader(|conn| {
                let v62: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = 62)",
                        [],
                        |r| r.get(0),
                    )
                    .map_db()?;
                let v63: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = 63)",
                        [],
                        |r| r.get(0),
                    )
                    .map_db()?;
                let tbl: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'fabushi_shop_goods')",
                        [],
                        |r| r.get(0),
                    )
                    .map_db()?;
                Ok((v62, v63, tbl))
            })
            .expect("check v63 schema");
        assert!(has_v62, "V62 migration must remain registered");
        assert!(has_v63, "V63 Fabushi Shop migration must be applied");
        assert!(has_table, "fabushi_shop_goods table must exist");

        let g1 = db
            .create_shop_goods(&sample_input(101, "Rust Async Field Guide", "digital"))
            .expect("create g1");
        assert!(g1.id.starts_with("fgoods_"));
        assert_eq!(g1.owner_user_id, 101);
        assert_eq!(g1.seller_actor_id, "user:101");
        assert_eq!(g1.price_cents, 1990);
        assert_eq!(g1.currency, "CNY");
        assert_eq!(g1.stock, 25);
        assert_eq!(g1.status, FabushiShopGoodsStatus::OnSale);
        assert_eq!(g1.images.len(), 2);

        let mut bot_input = sample_input(202, "Bot Sticker Pack", "merch");
        bot_input.seller_actor_id = "bot:600042".to_string();
        bot_input.seller_kind = "bot".to_string();
        bot_input.seller_bot_id = Some("600042".to_string());
        bot_input.seller_name = "ShopBot".to_string();
        bot_input.status = FabushiShopGoodsStatus::Draft;
        bot_input.price_cents = 990;
        let g2 = db.create_shop_goods(&bot_input).expect("create g2");

        // get_shop_goods
        let fetched = db
            .get_shop_goods(&g1.id)
            .expect("get g1")
            .expect("g1 exists");
        assert_eq!(fetched, g1);

        // Public list hides user 202's Draft from anonymous/other viewers; owner 202 sees both g1 and g2.
        let (pub_items, pub_total) = db
            .list_shop_goods(&ShopGoodsListQuery::default())
            .expect("list public");
        assert_eq!(pub_total, 1);
        assert_eq!(pub_items.len(), 1);
        assert_eq!(pub_items[0].id, g1.id);

        let (all_items, all_total) = db
            .list_shop_goods_for_viewer(&ShopGoodsListQuery::default(), 202)
            .expect("list all for owner 202");
        assert_eq!(all_total, 2);
        assert_eq!(all_items.len(), 2);

        // filter by status (CN alias)
        let (on_sale, on_sale_total) = db
            .list_shop_goods(&ShopGoodsListQuery {
                status: Some("在售".to_string()),
                ..Default::default()
            })
            .expect("list on_sale");
        assert_eq!(on_sale_total, 1);
        assert_eq!(on_sale[0].id, g1.id);

        // filter by seller_bot_id & category as Draft owner 202
        let (bot_items, bot_total) = db
            .list_shop_goods_for_viewer(
                &ShopGoodsListQuery {
                    seller_bot_id: Some("600042".to_string()),
                    category: Some("MERCH".to_string()),
                    ..Default::default()
                },
                202,
            )
            .expect("list by bot");
        assert_eq!(bot_total, 1);
        assert_eq!(bot_items[0].id, g2.id);

        // search query `q` + pagination
        let (search_items, search_total) = db
            .list_shop_goods(&ShopGoodsListQuery {
                q: Some("rust async".to_string()),
                limit: Some(1),
                offset: Some(0),
                ..Default::default()
            })
            .expect("search q");
        assert_eq!(search_total, 1);
        assert_eq!(search_items[0].id, g1.id);

        // update_shop_goods by owner
        let updated = db
            .update_shop_goods(
                &g1.id,
                101,
                &ShopGoodsPatchInput {
                    price_cents: Some(1490),
                    stock: Some(0),
                    status: Some(FabushiShopGoodsStatus::SoldOut),
                    cover_image_url: Some(None),
                    ..Default::default()
                },
            )
            .expect("owner update");
        assert_eq!(updated.price_cents, 1490);
        assert_eq!(updated.stock, 0);
        assert_eq!(updated.status, FabushiShopGoodsStatus::SoldOut);
        assert_eq!(updated.cover_image_url, None);
        assert_eq!(updated.title, g1.title);

        // soft_delete_shop_goods by owner
        assert!(db.soft_delete_shop_goods(&g1.id, 101).expect("delete g1"));
        assert!(
            !db.soft_delete_shop_goods(&g1.id, 101)
                .expect("second delete is false")
        );
        assert!(db.get_shop_goods(&g1.id).expect("get deleted").is_none());

        let (remaining, rem_total) = db
            .list_shop_goods_for_viewer(&ShopGoodsListQuery::default(), 202)
            .expect("list remaining for owner 202");
        assert_eq!(rem_total, 1);
        assert_eq!(remaining[0].id, g2.id);
    }

    #[test]
    fn v63_shop_goods_enforces_owner_user_id_on_update_and_delete() {
        let db = ServerDatabase::open_in_memory().expect("open in-memory db");
        let goods = db
            .create_shop_goods(&sample_input(301, "Limited Edition Poster", "physical"))
            .expect("create goods");

        let upd_err = db
            .update_shop_goods(
                &goods.id,
                999,
                &ShopGoodsPatchInput {
                    price_cents: Some(1),
                    ..Default::default()
                },
            )
            .expect_err("non-owner update must fail");
        assert!(matches!(upd_err, TelegramError::PermissionDenied(_)));

        let del_err = db
            .soft_delete_shop_goods(&goods.id, 999)
            .expect_err("non-owner delete must fail");
        assert!(matches!(del_err, TelegramError::PermissionDenied(_)));

        // Verify listing remained intact.
        let reloaded = db
            .get_shop_goods(&goods.id)
            .expect("reload goods")
            .expect("still exists");
        assert_eq!(reloaded.price_cents, 1990);
        assert_eq!(
            db.get_shop_seller_owner("user:301").expect("seller owner"),
            Some(301)
        );
    }
}
