//! Canonical Wire Contracts for Fabushi Shop / Goods ("商品" / `/api/v1/fabushi/shop/*`).
//!
//! Shared across `gpui_telegram_server`, `gpui_telegram_client`, and `gpui_telegram_desktop`
//! for Human + Bot storefronts, goods CRUD, pricing helpers, and listing queries.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::moderation_contracts::ContentVisibility;

/// Default currency code for Fabushi Shop goods listings.
pub const DEFAULT_SHOP_CURRENCY: &str = "CNY";

/// Default seller kind when omitted on wire payloads.
pub const DEFAULT_SHOP_SELLER_KIND: &str = "human";

/// Default goods category when omitted on wire payloads.
pub const DEFAULT_SHOP_GOODS_CATEGORY: &str = "general";

/// Maximum permitted goods unit price in cents (`100_000_000.00` yuan = 10,000,000,000 cents).
pub const MAX_SHOP_GOODS_PRICE_CENTS: i64 = 100_000_000_00;

/// Maximum number of gallery images attached to a goods listing.
pub const MAX_SHOP_GOODS_IMAGES: usize = 9;

/// Maximum title length (Unicode scalar values) for a goods listing.
pub const MAX_SHOP_GOODS_TITLE_CHARS: usize = 120;

/// Maximum description length (Unicode scalar values) for a goods listing.
pub const MAX_SHOP_GOODS_DESCRIPTION_CHARS: usize = 4_000;

fn default_currency() -> String {
    DEFAULT_SHOP_CURRENCY.to_string()
}

fn default_seller_kind() -> String {
    DEFAULT_SHOP_SELLER_KIND.to_string()
}

fn default_goods_category() -> String {
    DEFAULT_SHOP_GOODS_CATEGORY.to_string()
}

fn default_initial_stock() -> i64 {
    1
}

/// Lifecycle status of a Fabushi Shop goods listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FabushiShopGoodsStatus {
    Draft,
    #[default]
    OnSale,
    SoldOut,
    OffShelf,
}

impl FabushiShopGoodsStatus {
    /// Returns the canonical wire `snake_case` identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::OnSale => "on_sale",
            Self::SoldOut => "sold_out",
            Self::OffShelf => "off_shelf",
        }
    }

    /// Returns a concise Chinese storefront display label.
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Draft => "草稿",
            Self::OnSale => "在售",
            Self::SoldOut => "售罄",
            Self::OffShelf => "已下架",
        }
    }

    /// Parses canonical or lenient English/Chinese aliases into [`FabushiShopGoodsStatus`].
    pub fn from_str_lenient(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_lowercase();
        match normalized.as_str() {
            "draft" | "草稿" => Some(Self::Draft),
            "on_sale" | "onsale" | "on-sale" | "active" | "published" | "selling" | "在售"
            | "上架" => Some(Self::OnSale),
            "sold_out" | "soldout" | "sold-out" | "out_of_stock" | "售罄" | "已售罄" => {
                Some(Self::SoldOut)
            }
            "off_shelf" | "offshelf" | "off-shelf" | "archived" | "unpublished" | "delisted"
            | "下架" | "已下架" => Some(Self::OffShelf),
            _ => None,
        }
    }
}

impl fmt::Display for FabushiShopGoodsStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical wire representation of a Fabushi Shop goods listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabushiShopGoodsDto {
    pub id: String,
    #[serde(default)]
    pub owner_user_id: i64,
    #[serde(default)]
    pub seller_actor_id: String,
    #[serde(default = "default_seller_kind")]
    pub seller_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_bot_id: Option<String>,
    #[serde(default)]
    pub seller_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_avatar_url: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub price_cents: i64,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default)]
    pub stock: i64,
    #[serde(default)]
    pub status: FabushiShopGoodsStatus,
    #[serde(default = "default_goods_category")]
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default)]
    pub images: Vec<String>,
    #[serde(default)]
    pub sales_count: i64,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub visibility: ContentVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_summary: Option<String>,
}

impl Default for FabushiShopGoodsDto {
    fn default() -> Self {
        Self {
            id: String::new(),
            owner_user_id: 0,
            seller_actor_id: String::new(),
            seller_kind: default_seller_kind(),
            seller_bot_id: None,
            seller_name: String::new(),
            seller_avatar_url: None,
            title: String::new(),
            description: String::new(),
            price_cents: 0,
            currency: default_currency(),
            stock: 0,
            status: FabushiShopGoodsStatus::OnSale,
            category: default_goods_category(),
            cover_image_url: None,
            images: Vec::new(),
            sales_count: 0,
            created_at_ms: 0,
            updated_at_ms: 0,
            visibility: ContentVisibility::Public,
            moderation_status: None,
            moderation_summary: None,
        }
    }
}

/// Request payload for `POST /api/v1/fabushi/shop/goods`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateShopGoodsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_avatar_url: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub price_cents: i64,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default = "default_initial_stock")]
    pub stock: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<FabushiShopGoodsStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default)]
    pub images: Vec<String>,
    #[serde(default)]
    pub visibility: ContentVisibility,
}

impl Default for CreateShopGoodsRequest {
    fn default() -> Self {
        Self {
            seller_kind: None,
            seller_bot_id: None,
            seller_name: None,
            seller_avatar_url: None,
            title: String::new(),
            description: String::new(),
            price_cents: 0,
            currency: default_currency(),
            stock: default_initial_stock(),
            status: None,
            category: None,
            cover_image_url: None,
            images: Vec::new(),
            visibility: ContentVisibility::Public,
        }
    }
}

/// Request payload for `PUT /api/v1/fabushi/shop/goods/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateShopGoodsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_cents: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stock: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<FabushiShopGoodsStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_image_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<ContentVisibility>,
}

/// Query parameters for `GET /api/v1/fabushi/shop/goods`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShopGoodsListQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_actor_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
}

/// Response payload for `GET /api/v1/fabushi/shop/goods`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShopGoodsListResponse {
    #[serde(default)]
    pub goods: Vec<FabushiShopGoodsDto>,
    #[serde(default)]
    pub total: usize,
}

/// Response payload for `POST/PUT /api/v1/fabushi/shop/goods` mutations (and single-item `GET`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShopGoodsMutationResponse {
    pub goods: FabushiShopGoodsDto,
}

/// Response payload for `DELETE /api/v1/fabushi/shop/goods/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteShopGoodsResponse {
    pub id: String,
    pub deleted: bool,
}

/// Formats an integer cent price for storefront display without floating-point drift.
///
/// Returns `"免费"` for `price_cents <= 0`, `"¥19.90"` for `1990` in `"CNY"` (or empty currency),
/// and currency-prefixed strings for other ISO codes (`USD`, `EUR`, `GBP`, `HKD`, etc.).
pub fn format_price_cny(price_cents: i64, currency: &str) -> String {
    if price_cents <= 0 {
        return "免费".to_string();
    }
    let major = price_cents / 100;
    let minor = price_cents % 100;
    let code = currency.trim().to_ascii_uppercase();
    match code.as_str() {
        "" | "CNY" | "RMB" | "JPY" => format!("¥{major}.{minor:02}"),
        "USD" => format!("${major}.{minor:02}"),
        "EUR" => format!("€{major}.{minor:02}"),
        "GBP" => format!("£{major}.{minor:02}"),
        "HKD" => format!("HK${major}.{minor:02}"),
        other => format!("{other} {major}.{minor:02}"),
    }
}

/// Parses a human/LLM decimal price string (e.g. `"19.90"`, `"¥29.9"`, `"0"`, `"CNY 100"`) into
/// exact integer cents without floating-point drift.
///
/// Rejects negative values, malformed inputs, >2 fractional decimal digits, or amounts exceeding
/// [`MAX_SHOP_GOODS_PRICE_CENTS`] (`100_000_000_00`).
pub fn parse_price_to_cents(input: &str) -> Option<i64> {
    let mut s = input.trim();
    if s.is_empty() {
        return None;
    }

    // Strip at most one leading currency symbol or 3-letter code prefix.
    if let Some(rest) = s
        .strip_prefix('¥')
        .or_else(|| s.strip_prefix('￥'))
        .or_else(|| s.strip_prefix('$'))
        .or_else(|| s.strip_prefix('€'))
        .or_else(|| s.strip_prefix('£'))
    {
        s = rest.trim_start();
    } else if s.len() >= 3 && s.as_bytes()[..3].iter().all(u8::is_ascii_alphabetic) {
        let prefix = s[..3].to_ascii_uppercase();
        if matches!(prefix.as_str(), "CNY" | "RMB" | "USD" | "EUR" | "GBP" | "HKD") {
            s = s[3..].trim_start();
        }
    }

    if s.is_empty() || s.starts_with('-') || s.starts_with('+') {
        return None;
    }

    let (whole_str, frac_str) = match s.split_once('.') {
        Some((w, f)) => {
            if f.contains('.') {
                return None;
            }
            (w, f)
        }
        None => (s, ""),
    };

    if whole_str.is_empty() && frac_str.is_empty() {
        return None;
    }
    if !whole_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if frac_str.len() > 2 {
        return None;
    }

    let whole: i64 = if whole_str.is_empty() {
        0
    } else {
        whole_str.parse::<i64>().ok()?
    };
    let frac_cents: i64 = match frac_str.len() {
        0 => 0,
        1 => i64::from(frac_str.as_bytes()[0] - b'0') * 10,
        2 => frac_str.parse::<i64>().ok()?,
        _ => return None,
    };

    let total = whole.checked_mul(100)?.checked_add(frac_cents)?;
    if !(0..=MAX_SHOP_GOODS_PRICE_CENTS).contains(&total) {
        return None;
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shop_goods_status_roundtrip_and_lenient_parsing() {
        for (status, wire) in [
            (FabushiShopGoodsStatus::Draft, "draft"),
            (FabushiShopGoodsStatus::OnSale, "on_sale"),
            (FabushiShopGoodsStatus::SoldOut, "sold_out"),
            (FabushiShopGoodsStatus::OffShelf, "off_shelf"),
        ] {
            assert_eq!(status.as_str(), wire);
            assert_eq!(status.to_string(), wire);
            let serialized = serde_json::to_string(&status).expect("serialize status");
            assert_eq!(serialized, format!("\"{wire}\""));
            let parsed: FabushiShopGoodsStatus =
                serde_json::from_str(&serialized).expect("deserialize status");
            assert_eq!(parsed, status);
            assert_eq!(FabushiShopGoodsStatus::from_str_lenient(wire), Some(status));
        }

        assert_eq!(
            FabushiShopGoodsStatus::from_str_lenient("在售"),
            Some(FabushiShopGoodsStatus::OnSale)
        );
        assert_eq!(
            FabushiShopGoodsStatus::from_str_lenient("On-Sale"),
            Some(FabushiShopGoodsStatus::OnSale)
        );
        assert_eq!(
            FabushiShopGoodsStatus::from_str_lenient("售罄"),
            Some(FabushiShopGoodsStatus::SoldOut)
        );
        assert_eq!(
            FabushiShopGoodsStatus::from_str_lenient("已下架"),
            Some(FabushiShopGoodsStatus::OffShelf)
        );
        assert_eq!(
            FabushiShopGoodsStatus::from_str_lenient("草稿"),
            Some(FabushiShopGoodsStatus::Draft)
        );
        assert_eq!(FabushiShopGoodsStatus::from_str_lenient("unknown"), None);
    }

    #[test]
    fn shop_goods_contracts_roundtrip_serde() {
        let dto = FabushiShopGoodsDto {
            id: "fgoods_01".to_string(),
            owner_user_id: 7,
            seller_actor_id: "bot:42".to_string(),
            seller_kind: "bot".to_string(),
            seller_bot_id: Some("42".to_string()),
            seller_name: "ShopKeeperBot".to_string(),
            seller_avatar_url: Some("https://cdn.example.com/bot.png".to_string()),
            title: "Rust Systems Architecture Notes".to_string(),
            description: "Hand-curated digital guide covering async Rust & SQLite WAL.".to_string(),
            price_cents: 1990,
            currency: "CNY".to_string(),
            stock: 50,
            status: FabushiShopGoodsStatus::OnSale,
            category: "digital".to_string(),
            cover_image_url: Some("https://cdn.example.com/cover.png".to_string()),
            images: vec![
                "https://cdn.example.com/cover.png".to_string(),
                "/api/v1/media/med_123".to_string(),
            ],
            sales_count: 12,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_005_000,
            visibility: ContentVisibility::Public,
            moderation_status: None,
            moderation_summary: None,
        };

        let list = ShopGoodsListResponse {
            goods: vec![dto.clone()],
            total: 1,
        };
        let raw_list = serde_json::to_string(&list).expect("serialize list");
        let parsed_list: ShopGoodsListResponse =
            serde_json::from_str(&raw_list).expect("deserialize list");
        assert_eq!(parsed_list, list);

        let mutation = ShopGoodsMutationResponse { goods: dto };
        let raw_mut = serde_json::to_string(&mutation).expect("serialize mutation");
        let parsed_mut: ShopGoodsMutationResponse =
            serde_json::from_str(&raw_mut).expect("deserialize mutation");
        assert_eq!(parsed_mut, mutation);

        let create_min: CreateShopGoodsRequest =
            serde_json::from_str(r#"{"title":"Sticker Pack","price_cents":990}"#)
                .expect("deserialize minimal create request");
        assert_eq!(create_min.currency, "CNY");
        assert_eq!(create_min.stock, 1);
        assert!(create_min.images.is_empty());

        let update = UpdateShopGoodsRequest {
            price_cents: Some(1590),
            stock: Some(0),
            status: Some(FabushiShopGoodsStatus::SoldOut),
            ..Default::default()
        };
        let raw_upd = serde_json::to_string(&update).expect("serialize update");
        let parsed_upd: UpdateShopGoodsRequest =
            serde_json::from_str(&raw_upd).expect("deserialize update");
        assert_eq!(parsed_upd, update);

        let query = ShopGoodsListQuery {
            status: Some("on_sale".to_string()),
            category: Some("digital".to_string()),
            q: Some("rust".to_string()),
            limit: Some(20),
            offset: Some(0),
            ..Default::default()
        };
        let raw_q = serde_json::to_string(&query).expect("serialize query");
        let parsed_q: ShopGoodsListQuery = serde_json::from_str(&raw_q).expect("deserialize query");
        assert_eq!(parsed_q, query);

        let del = DeleteShopGoodsResponse {
            id: "fgoods_01".to_string(),
            deleted: true,
        };
        let raw_del = serde_json::to_string(&del).expect("serialize delete");
        let parsed_del: DeleteShopGoodsResponse =
            serde_json::from_str(&raw_del).expect("deserialize delete");
        assert_eq!(parsed_del, del);
    }

    #[test]
    fn price_formatting_and_exact_cent_parsing() {
        assert_eq!(format_price_cny(1990, "CNY"), "¥19.90");
        assert_eq!(format_price_cny(1990, ""), "¥19.90");
        assert_eq!(format_price_cny(5, "CNY"), "¥0.05");
        assert_eq!(format_price_cny(0, "CNY"), "免费");
        assert_eq!(format_price_cny(-100, "CNY"), "免费");
        assert_eq!(format_price_cny(2999, "USD"), "$29.99");
        assert_eq!(format_price_cny(1500, "EUR"), "€15.00");

        assert_eq!(parse_price_to_cents("0"), Some(0));
        assert_eq!(parse_price_to_cents("0.00"), Some(0));
        assert_eq!(parse_price_to_cents("19.9"), Some(1990));
        assert_eq!(parse_price_to_cents("19.90"), Some(1990));
        assert_eq!(parse_price_to_cents("19.99"), Some(1999));
        assert_eq!(parse_price_to_cents("0.29"), Some(29));
        assert_eq!(parse_price_to_cents("¥19.90"), Some(1990));
        assert_eq!(parse_price_to_cents("￥ 29.95"), Some(2995));
        assert_eq!(parse_price_to_cents("CNY 100"), Some(10000));
        assert_eq!(parse_price_to_cents(".5"), Some(50));
        assert_eq!(parse_price_to_cents(".05"), Some(5));
        assert_eq!(
            parse_price_to_cents("100000000.00"),
            Some(MAX_SHOP_GOODS_PRICE_CENTS)
        );

        // Reject negative, over-max, >2 decimals, malformed, or overflowing inputs.
        for bad in [
            "",
            "   ",
            ".",
            "-1",
            "-0.01",
            "¥-5",
            "+10",
            "1.234",
            "1.2.3",
            "100000000.01",
            "999999999999999999999",
            "19,90",
            "free",
            "abc",
        ] {
            assert_eq!(
                parse_price_to_cents(bad),
                None,
                "expected `{bad}` to be rejected"
            );
        }
    }
}
