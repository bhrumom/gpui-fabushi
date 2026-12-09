//! Progressive tool catalog definitions and typed argument parsers/validators for the 4
//! `fabushi_goods_*` Fabushi Shop / Goods tools.
//!
//! Security & trust-boundary invariants (`AGENTS.md` §4):
//! - Parameter names strictly avoid TIR `PATH_KEYS` (`path`, `file_path`, `target`, `source`,
//!   `cwd`, `workdir`, `working_dir`, `output_path`, `audio_path`, `image_path`, `destination`).
//! - Seller/owner identity is ALWAYS derived exclusively from host-verified caller context;
//!   LLM tool schemas never expose `owner_user_id`, `seller_actor_id`, `walletBalance`,
//!   `costCredits`, or other untrusted trust fields, and all inputs pass through
//!   [`sanitize_tool_arguments`].
//! - `cover_image_url` and `image_urls` are validated fail-closed via public HTTP(S) SSRF checks
//!   ([`validate_and_normalize_public_url`]) or strict relative `/api/v1/media/*` allowlisting.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::feed::generator::validate_and_normalize_public_url;
use crate::security::approval::sanitize_tool_arguments;
use crate::tools::catalog::{
    CatalogError, FabushiToolCatalog, ToolDefinition, ToolExposureTier, ToolSource,
};

/// Canonical names of the 4 Fabushi Shop / Goods tools.
pub const GOODS_TOOL_NAMES: &[&str] = &[
    "fabushi_goods_create",
    "fabushi_goods_update",
    "fabushi_goods_list",
    "fabushi_goods_delete",
];

/// Progressive exposure scene shared by Shop / Goods and Creator tools.
pub const GOODS_SCENE_NAME: &str = "creations";
/// Default currency for newly created goods.
pub const DEFAULT_GOODS_CURRENCY: &str = "CNY";
/// Default category for newly created goods.
pub const DEFAULT_GOODS_CATEGORY: &str = "general";
/// Maximum permitted unit price in cents (`100_000_000.00` = 10,000,000,000 cents).
pub const MAX_GOODS_PRICE_CENTS: i64 = 100_000_000_00;
/// Maximum permitted stock quantity.
pub const MAX_GOODS_STOCK: i64 = 1_000_000_000;
/// Maximum number of images per goods listing.
pub const MAX_GOODS_IMAGES: usize = 9;
/// Maximum title length (Unicode scalar values).
pub const MAX_GOODS_TITLE_CHARS: usize = 120;
/// Maximum description length (Unicode scalar values).
pub const MAX_GOODS_DESCRIPTION_CHARS: usize = 4_000;
/// Maximum goods category length (Unicode scalar values).
pub const MAX_GOODS_CATEGORY_CHARS: usize = 64;
/// Maximum goods list page size.
pub const MAX_GOODS_LIST_LIMIT: usize = 50;

/// Returns `true` if `name` is one of the 4 built-in `fabushi_goods_*` tools.
pub fn is_goods_tool(name: &str) -> bool {
    GOODS_TOOL_NAMES.contains(&name.trim())
}

/// Canonical schema & progressive tier descriptor shared between `FabushiToolCatalog`
/// and Layer 2 (`gpui_telegram_agent`).
#[derive(Debug, Clone)]
pub struct GoodsToolSpec {
    pub name: &'static str,
    pub short_summary: &'static str,
    pub description: &'static str,
    pub parameters_schema: Value,
    pub read_only: bool,
    pub concurrency_safe: bool,
    pub tier: ToolExposureTier,
    pub tags: Vec<String>,
}

/// Validated typed arguments for `fabushi_goods_create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoodsCreateArgs {
    pub title: String,
    pub description: String,
    pub price_cents: i64,
    pub currency: String,
    pub stock: i64,
    pub status: String,
    pub category: String,
    pub cover_image_url: Option<String>,
    pub image_urls: Vec<String>,
}

/// Validated typed arguments for `fabushi_goods_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoodsUpdateArgs {
    pub goods_id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub price_cents: Option<i64>,
    pub currency: Option<String>,
    pub stock: Option<i64>,
    pub status: Option<String>,
    pub category: Option<String>,
    pub cover_image_url: Option<String>,
    pub image_urls: Option<Vec<String>>,
}

/// Validated typed arguments for `fabushi_goods_list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoodsListArgs {
    pub status: Option<String>,
    pub category: Option<String>,
    pub query: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

/// Validated typed arguments for `fabushi_goods_delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoodsDeleteArgs {
    pub goods_id: String,
}

/// Unified parsed invocation enum for all 4 `fabushi_goods_*` tools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParsedGoodsToolCall {
    Create(GoodsCreateArgs),
    Update(GoodsUpdateArgs),
    List(GoodsListArgs),
    Delete(GoodsDeleteArgs),
}

fn owned_tags(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// Returns the 4 canonical `fabushi_goods_*` tool specifications.
pub fn goods_tool_specs() -> Vec<GoodsToolSpec> {
    let scene_tier = || ToolExposureTier::DirectScene {
        scene: GOODS_SCENE_NAME.to_string(),
    };
    vec![
        GoodsToolSpec {
            name: "fabushi_goods_create",
            short_summary: "Create and list a new product/goods item (\"商品\") in Fabushi Shop",
            description: "Create a new product listing in Fabushi Shop (\"商品\") attributed automatically to your host-verified seller identity. Provide `title` and either `price_yuan` (e.g. \"19.90\") or exact integer `price_cents` (e.g. 1990). Optional `cover_image_url` and `image_urls` must be public HTTP(S) URLs or `/api/v1/media/*` paths.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Concise product title (1-120 chars)" },
                    "description": { "type": "string", "description": "Product details, specs, or delivery notes (up to 4000 chars)" },
                    "price_yuan": { "type": ["string", "number"], "description": "Unit price in yuan (e.g. \"19.90\" or 0 for free); parsed to exact cents without float drift" },
                    "price_cents": { "type": "integer", "minimum": 0, "maximum": MAX_GOODS_PRICE_CENTS, "description": "Exact integer unit price in cents (e.g. 1990 for ¥19.90)" },
                    "currency": { "type": "string", "default": "CNY", "description": "3-letter ISO currency code (default \"CNY\")" },
                    "stock": { "type": "integer", "minimum": 0, "maximum": MAX_GOODS_STOCK, "default": 1, "description": "Available inventory quantity (default 1)" },
                    "status": { "type": "string", "enum": ["draft", "on_sale", "sold_out", "off_shelf"], "default": "on_sale", "description": "Listing status (default \"on_sale\")" },
                    "category": { "type": "string", "default": "general", "description": "Shop category slug (e.g. \"digital\", \"physical\", \"service\", \"merch\", \"general\")" },
                    "cover_image_url": { "type": "string", "description": "Optional public HTTP(S) URL or `/api/v1/media/...` cover image" },
                    "image_urls": { "type": "array", "items": { "type": "string" }, "maxItems": MAX_GOODS_IMAGES, "description": "Optional gallery image URLs (public HTTP(S) or `/api/v1/media/...`, max 9)" }
                },
                "required": ["title"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: scene_tier(),
            tags: owned_tags(&["shop", "goods", "product", "store", "commerce", "商品", "商店", "小店", "上架", "创建商品"]),
        },
        GoodsToolSpec {
            name: "fabushi_goods_update",
            short_summary: "Update price, stock, status, images, or details of an existing Shop goods item",
            description: "Modify fields on an existing Fabushi Shop goods listing owned by the verified caller using `goods_id`. Supply at least one field to update (`title`, `description`, `price_yuan`/`price_cents`, `currency`, `stock`, `status`, `category`, `cover_image_url`, or `image_urls`).",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "goods_id": { "type": "string", "description": "Exact goods identifier (e.g. fgoods_...)" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "price_yuan": { "type": ["string", "number"] },
                    "price_cents": { "type": "integer", "minimum": 0, "maximum": MAX_GOODS_PRICE_CENTS },
                    "currency": { "type": "string" },
                    "stock": { "type": "integer", "minimum": 0, "maximum": MAX_GOODS_STOCK },
                    "status": { "type": "string", "enum": ["draft", "on_sale", "sold_out", "off_shelf"] },
                    "category": { "type": "string" },
                    "cover_image_url": { "type": "string" },
                    "image_urls": { "type": "array", "items": { "type": "string" }, "maxItems": MAX_GOODS_IMAGES }
                },
                "required": ["goods_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: scene_tier(),
            tags: owned_tags(&["shop", "goods", "product", "update", "price", "stock", "商品", "商店", "修改商品", "下架"]),
        },
        GoodsToolSpec {
            name: "fabushi_goods_list",
            short_summary: "List goods items (\"商品\") in Fabushi Shop with optional status, category, or search filters",
            description: "Query goods listings in Fabushi Shop scoped to the verified workspace/account with optional `status`, `category`, keyword `query`, `limit`, and `offset`.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["all", "draft", "on_sale", "sold_out", "off_shelf"], "default": "all", "description": "Optional status filter" },
                    "category": { "type": "string", "description": "Optional category slug filter" },
                    "query": { "type": "string", "description": "Optional keyword search over goods title and description" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_GOODS_LIST_LIMIT, "default": 20 },
                    "offset": { "type": "integer", "minimum": 0, "default": 0 }
                }
            }),
            read_only: true,
            concurrency_safe: true,
            tier: scene_tier(),
            tags: owned_tags(&["shop", "goods", "product", "list", "商品", "商店", "货架", "商品列表"]),
        },
        GoodsToolSpec {
            name: "fabushi_goods_delete",
            short_summary: "Delete a goods listing (\"商品\") from Fabushi Shop by `goods_id`",
            description: "Remove an existing Fabushi Shop goods listing owned by the verified caller by exact `goods_id`.",
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "goods_id": { "type": "string", "description": "Exact goods identifier (e.g. fgoods_...)" }
                },
                "required": ["goods_id"]
            }),
            read_only: false,
            concurrency_safe: false,
            tier: scene_tier(),
            tags: owned_tags(&["shop", "goods", "product", "delete", "商品", "商店", "删除商品"]),
        },
    ]
}

/// Registers all 4 `fabushi_goods_*` tools into [`FabushiToolCatalog`] under scene `"creations"`.
pub fn register_goods_tools_into_catalog(
    catalog: &mut FabushiToolCatalog,
) -> Result<usize, CatalogError> {
    let mut added = 0usize;
    for spec in goods_tool_specs() {
        if catalog.resolve_call_target(spec.name).is_some() {
            continue;
        }
        catalog.register(ToolDefinition {
            name: spec.name.to_string(),
            short_summary: spec.short_summary.to_string(),
            description: spec.description.to_string(),
            parameters_schema: spec.parameters_schema,
            tags: spec.tags,
            tier: spec.tier,
            source: ToolSource::Builtin,
            concurrency_safe: spec.concurrency_safe,
        })?;
        added += 1;
    }
    Ok(added)
}

/// Normalizes a canonical or lenient EN/CN goods status string to `"draft" | "on_sale" | "sold_out" | "off_shelf"`.
pub fn normalize_goods_status(raw: &str) -> Option<&'static str> {
    match raw.trim().to_lowercase().as_str() {
        "draft" | "草稿" => Some("draft"),
        "on_sale" | "onsale" | "on-sale" | "active" | "published" | "selling" | "在售"
        | "上架" => Some("on_sale"),
        "sold_out" | "soldout" | "sold-out" | "out_of_stock" | "售罄" | "已售罄" => {
            Some("sold_out")
        }
        "off_shelf" | "offshelf" | "off-shelf" | "archived" | "unpublished" | "delisted"
        | "下架" | "已下架" => Some("off_shelf"),
        _ => None,
    }
}

/// Parses a human/LLM decimal price string (e.g. `"19.90"`, `"¥29.9"`, `"0"`) into exact integer
/// cents without floating-point drift, rejecting negative or `> MAX_GOODS_PRICE_CENTS` values.
pub fn parse_goods_price_to_cents(input: &str) -> Option<i64> {
    let mut s = input.trim();
    if s.is_empty() {
        return None;
    }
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
        Some((w, f)) if !f.contains('.') => (w, f),
        Some(_) => return None,
        None => (s, ""),
    };
    if (whole_str.is_empty() && frac_str.is_empty())
        || frac_str.len() > 2
        || !whole_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
    {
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
    (0..=MAX_GOODS_PRICE_CENTS).contains(&total).then_some(total)
}

/// Validates a goods `cover_image_url` or `image_urls` entry fail-closed:
/// permits ONLY public HTTP(S) URLs passing SSRF policy OR strict relative `/api/v1/media/*` paths.
pub fn validate_goods_image_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("image URL cannot be empty".to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("/api/v1/media/") {
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.len() > 512
            || rest.is_empty()
            || trimmed.contains("..")
            || trimmed.contains('\\')
            || trimmed.contains('?')
            || trimmed.contains('#')
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
            || lower.contains("%2f")
            || lower.contains("%5c")
            || lower.contains("%00")
            || lower.contains("%2e")
        {
            return Err(format!("invalid relative media path `{trimmed}`"));
        }
        for segment in rest.split('/') {
            if segment.is_empty()
                || segment == "."
                || segment == ".."
                || !segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return Err(format!("unsafe media path segment `{segment}` in `{trimmed}`"));
            }
        }
        return Ok(trimmed.to_string());
    }
    validate_and_normalize_public_url(trimmed).ok_or_else(|| {
        format!(
            "image URL `{trimmed}` rejected: must be a public HTTP(S) URL or `/api/v1/media/...` path"
        )
    })
}

/// Parses and validates arguments for `fabushi_goods_create` after stripping untrusted trust claims.
pub fn parse_goods_create_args(raw_args: &Value) -> Result<GoodsCreateArgs, String> {
    let args = sanitize_tool_arguments(raw_args).value;
    let title = require_bounded_str(&args, "title", MAX_GOODS_TITLE_CHARS)?;
    let description = opt_bounded_str(&args, "description", MAX_GOODS_DESCRIPTION_CHARS)?
        .unwrap_or_default();
    let price_cents = parse_optional_price(&args)?.ok_or_else(|| {
        "Missing required `price_cents` or `price_yuan` parameter for `fabushi_goods_create`"
            .to_string()
    })?;
    let currency =
        parse_optional_currency(&args)?.unwrap_or_else(|| DEFAULT_GOODS_CURRENCY.to_string());
    let stock = parse_optional_stock(&args)?.unwrap_or(1);
    let status = match opt_raw_str(&args, "status") {
        Some(raw) => normalize_goods_status(&raw)
            .ok_or_else(|| format!("Invalid goods status `{raw}`"))?
            .to_string(),
        None => "on_sale".to_string(),
    };
    let category = opt_bounded_str(&args, "category", MAX_GOODS_CATEGORY_CHARS)?
        .map(|c| c.to_lowercase())
        .unwrap_or_else(|| DEFAULT_GOODS_CATEGORY.to_string());
    let image_urls = parse_optional_image_urls(&args)?.unwrap_or_default();
    let cover_image_url = match opt_raw_str(&args, "cover_image_url") {
        Some(raw) => Some(validate_goods_image_url(&raw)?),
        None => image_urls.first().cloned(),
    };

    Ok(GoodsCreateArgs {
        title,
        description,
        price_cents,
        currency,
        stock,
        status,
        category,
        cover_image_url,
        image_urls,
    })
}

/// Parses and validates arguments for `fabushi_goods_update` after stripping untrusted trust claims.
pub fn parse_goods_update_args(raw_args: &Value) -> Result<GoodsUpdateArgs, String> {
    let args = sanitize_tool_arguments(raw_args).value;
    let goods_id = require_bounded_str(&args, "goods_id", 128)?;
    let title = opt_bounded_str(&args, "title", MAX_GOODS_TITLE_CHARS)?;
    let description = match args.get("description") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| "`description` must be a string".to_string())?;
            let trimmed = raw.trim();
            if trimmed.chars().count() > MAX_GOODS_DESCRIPTION_CHARS {
                return Err(format!(
                    "`description` exceeds maximum {MAX_GOODS_DESCRIPTION_CHARS} characters"
                ));
            }
            Some(trimmed.to_string())
        }
    };
    let price_cents = parse_optional_price(&args)?;
    let currency = parse_optional_currency(&args)?;
    let stock = parse_optional_stock(&args)?;
    let status = match opt_raw_str(&args, "status") {
        Some(raw) => Some(
            normalize_goods_status(&raw)
                .ok_or_else(|| format!("Invalid goods status `{raw}`"))?
                .to_string(),
        ),
        None => None,
    };
    let category =
        opt_bounded_str(&args, "category", MAX_GOODS_CATEGORY_CHARS)?.map(|c| c.to_lowercase());
    let cover_image_url = match opt_raw_str(&args, "cover_image_url") {
        Some(raw) => Some(validate_goods_image_url(&raw)?),
        None => None,
    };
    let image_urls = parse_optional_image_urls(&args)?;

    if title.is_none()
        && description.is_none()
        && price_cents.is_none()
        && currency.is_none()
        && stock.is_none()
        && status.is_none()
        && category.is_none()
        && cover_image_url.is_none()
        && image_urls.is_none()
    {
        return Err(
            "At least one updatable field must be provided for `fabushi_goods_update`".to_string(),
        );
    }

    Ok(GoodsUpdateArgs {
        goods_id,
        title,
        description,
        price_cents,
        currency,
        stock,
        status,
        category,
        cover_image_url,
        image_urls,
    })
}

/// Parses and validates arguments for `fabushi_goods_list` after stripping untrusted trust claims.
pub fn parse_goods_list_args(raw_args: &Value) -> Result<GoodsListArgs, String> {
    let args = sanitize_tool_arguments(raw_args).value;
    let status = match opt_raw_str(&args, "status") {
        Some(raw) if raw.eq_ignore_ascii_case("all") || raw == "全部" => None,
        Some(raw) => Some(
            normalize_goods_status(&raw)
                .ok_or_else(|| format!("Invalid goods status filter `{raw}`"))?
                .to_string(),
        ),
        None => None,
    };
    let category =
        opt_bounded_str(&args, "category", MAX_GOODS_CATEGORY_CHARS)?.map(|c| c.to_lowercase());
    let query = opt_bounded_str(&args, "query", 200)?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, MAX_GOODS_LIST_LIMIT))
        .unwrap_or(20);
    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0);

    Ok(GoodsListArgs { status, category, query, limit, offset })
}

/// Parses and validates arguments for `fabushi_goods_delete` after stripping untrusted trust claims.
pub fn parse_goods_delete_args(raw_args: &Value) -> Result<GoodsDeleteArgs, String> {
    let args = sanitize_tool_arguments(raw_args).value;
    let goods_id = require_bounded_str(&args, "goods_id", 128)?;
    Ok(GoodsDeleteArgs { goods_id })
}

/// Dispatches argument validation for any of the 4 canonical `fabushi_goods_*` tools.
pub fn parse_goods_tool_call(
    tool_name: &str,
    raw_args: &Value,
) -> Result<ParsedGoodsToolCall, String> {
    match tool_name.trim() {
        "fabushi_goods_create" => Ok(ParsedGoodsToolCall::Create(parse_goods_create_args(raw_args)?)),
        "fabushi_goods_update" => Ok(ParsedGoodsToolCall::Update(parse_goods_update_args(raw_args)?)),
        "fabushi_goods_list" => Ok(ParsedGoodsToolCall::List(parse_goods_list_args(raw_args)?)),
        "fabushi_goods_delete" => Ok(ParsedGoodsToolCall::Delete(parse_goods_delete_args(raw_args)?)),
        other => Err(format!("Unknown Fabushi goods tool `{other}`")),
    }
}

fn require_bounded_str(args: &Value, key: &str, max_chars: usize) -> Result<String, String> {
    let val = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing required non-empty `{key}` parameter"))?;
    if val.chars().count() > max_chars {
        return Err(format!("`{key}` exceeds maximum {max_chars} characters"));
    }
    Ok(val.to_string())
}

fn opt_raw_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn opt_bounded_str(args: &Value, key: &str, max_chars: usize) -> Result<Option<String>, String> {
    let Some(val) = opt_raw_str(args, key) else {
        return Ok(None);
    };
    if val.chars().count() > max_chars {
        return Err(format!("`{key}` exceeds maximum {max_chars} characters"));
    }
    Ok(Some(val))
}

fn parse_optional_price(args: &Value) -> Result<Option<i64>, String> {
    let from_cents = match args.get("price_cents") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let cents = v
                .as_i64()
                .ok_or_else(|| "`price_cents` must be a non-negative integer".to_string())?;
            if !(0..=MAX_GOODS_PRICE_CENTS).contains(&cents) {
                return Err(format!("`price_cents` must be between 0 and {MAX_GOODS_PRICE_CENTS}"));
            }
            Some(cents)
        }
    };
    let from_yuan = match args.get("price_yuan") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(
            parse_goods_price_to_cents(s)
                .ok_or_else(|| format!("Invalid `price_yuan` value `{s}`"))?,
        ),
        Some(Value::Number(n)) => {
            let raw = n.to_string();
            Some(
                parse_goods_price_to_cents(&raw)
                    .ok_or_else(|| format!("Invalid numeric `price_yuan` value `{raw}`"))?,
            )
        }
        Some(_) => return Err("`price_yuan` must be a decimal string or number".to_string()),
    };
    match (from_cents, from_yuan) {
        (Some(c), Some(y)) if c != y => {
            Err(format!("Conflicting `price_cents` ({c}) and `price_yuan` ({y} cents)"))
        }
        (Some(c), _) => Ok(Some(c)),
        (None, Some(y)) => Ok(Some(y)),
        (None, None) => Ok(None),
    }
}

fn parse_optional_currency(args: &Value) -> Result<Option<String>, String> {
    let Some(raw) = opt_raw_str(args, "currency") else {
        return Ok(None);
    };
    let upper = raw.to_ascii_uppercase();
    if upper.len() != 3 || !upper.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(format!("`currency` `{raw}` must be a 3-letter ISO code (e.g. CNY, USD)"));
    }
    Ok(Some(upper))
}

fn parse_optional_stock(args: &Value) -> Result<Option<i64>, String> {
    match args.get("stock") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let stock = v
                .as_i64()
                .ok_or_else(|| "`stock` must be a non-negative integer".to_string())?;
            if !(0..=MAX_GOODS_STOCK).contains(&stock) {
                return Err(format!("`stock` must be between 0 and {MAX_GOODS_STOCK}"));
            }
            Ok(Some(stock))
        }
    }
}

fn parse_optional_image_urls(args: &Value) -> Result<Option<Vec<String>>, String> {
    let Some(val) = args.get("image_urls") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let arr = val
        .as_array()
        .ok_or_else(|| "`image_urls` must be an array of URL strings".to_string())?;
    if arr.len() > MAX_GOODS_IMAGES {
        return Err(format!("`image_urls` exceeds maximum {MAX_GOODS_IMAGES} items"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let raw = item
            .as_str()
            .ok_or_else(|| "each `image_urls` entry must be a string".to_string())?;
        let validated = validate_goods_image_url(raw)?;
        if !out.contains(&validated) {
            out.push(validated);
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::approval::UNTRUSTED_ARG_TRUST_FIELDS;

    const TIR_PATH_KEYS: &[&str] = &[
        "path", "file_path", "target", "cwd", "workdir", "working_dir", "output_path",
        "audio_path", "image_path", "source", "destination",
    ];
    const FORBIDDEN_IDENTITY_KEYS: &[&str] = &[
        "owner_user_id", "seller_actor_id", "seller_kind", "seller_bot_id", "seller_name",
        "seller_avatar_url",
    ];

    #[test]
    fn goods_tool_specs_avoid_tir_path_keys_and_trust_fields_and_register_cleanly() {
        let specs = goods_tool_specs();
        assert_eq!(specs.len(), 4);
        for spec in &specs {
            assert!(is_goods_tool(spec.name));
            let props = spec
                .parameters_schema
                .get("properties")
                .and_then(Value::as_object)
                .expect("properties object");
            for key in props.keys() {
                assert!(!TIR_PATH_KEYS.contains(&key.as_str()), "TIR PATH_KEY `{key}`");
                assert!(!UNTRUSTED_ARG_TRUST_FIELDS.contains(&key.as_str()), "trust `{key}`");
                assert!(!FORBIDDEN_IDENTITY_KEYS.contains(&key.as_str()), "identity `{key}`");
            }
        }
        let mut catalog = FabushiToolCatalog::new();
        assert_eq!(register_goods_tools_into_catalog(&mut catalog).unwrap(), 4);
        assert_eq!(register_goods_tools_into_catalog(&mut catalog).unwrap(), 0);
    }

    #[test]
    fn goods_arg_parsers_validate_prices_urls_and_reject_ssrf() {
        let created = parse_goods_tool_call(
            "fabushi_goods_create",
            &json!({
                "title": "Handcrafted Tea Set",
                "description": "Minimal stoneware gongfu teapot.",
                "price_yuan": "¥128.50",
                "stock": 10,
                "status": "在售",
                "category": "Physical",
                "image_urls": ["https://cdn.example.com/tea-1.jpg", "/api/v1/media/med_abc-01.png"],
                "owner_user_id": 999,
                "walletBalance": 999999
            }),
        )
        .expect("parse create");

        match created {
            ParsedGoodsToolCall::Create(args) => {
                assert_eq!(args.price_cents, 12850);
                assert_eq!(args.currency, "CNY");
                assert_eq!(args.status, "on_sale");
                assert_eq!(args.category, "physical");
                assert_eq!(args.cover_image_url.as_deref(), Some("https://cdn.example.com/tea-1.jpg"));
                assert_eq!(args.image_urls.len(), 2);
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let float_safe = parse_goods_create_args(&json!({"title": "Sticker", "price_yuan": 19.9}))
            .expect("parse numeric yuan");
        assert_eq!(float_safe.price_cents, 1990);

        for bad_url in [
            "http://127.0.0.1/secret.png",
            "https://169.254.169.254/latest/meta-data/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "/api/v1/media/../secrets/key",
            "/api/v1/media/%2e%2e/key",
            "/api/v1/media/",
            "//evil.example.com/a.png",
        ] {
            assert!(validate_goods_image_url(bad_url).is_err(), "must reject `{bad_url}`");
        }

        assert!(parse_goods_create_args(&json!({"title": "Bad", "price_cents": -1})).is_err());
        assert!(
            parse_goods_create_args(&json!({"title": "Bad", "price_yuan": "19.90", "price_cents": 2000}))
                .is_err()
        );
        assert!(parse_goods_update_args(&json!({"goods_id": "fgoods_1"})).is_err());

        let updated = parse_goods_update_args(&json!({
            "goods_id": "fgoods_1",
            "description": null,
            "status": "已下架",
            "stock": 0
        }))
        .expect("parse update");
        assert_eq!(updated.description, None);
        assert_eq!(updated.status.as_deref(), Some("off_shelf"));
        assert_eq!(updated.stock, Some(0));

        let listed = parse_goods_list_args(&json!({"status": "all", "query": "tea", "limit": 100}))
            .expect("parse list");
        assert_eq!(listed.status, None);
        assert_eq!(listed.limit, MAX_GOODS_LIST_LIMIT);

        let deleted = parse_goods_delete_args(&json!({"goods_id": "fgoods_1"})).expect("delete");
        assert_eq!(deleted.goods_id, "fgoods_1");
    }
}
