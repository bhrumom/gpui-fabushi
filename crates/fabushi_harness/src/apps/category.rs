//! Canonical MiniApp Category Normalization & Game Unification (`fabushi_harness::apps::category`).
//!
//! Mirrors `gpui_telegram_proto::miniapp_package_contracts` category helpers with zero crate
//! dependency on `gpui_telegram_proto`, unifying Games as the canonical `"game"` MiniApp category.

/// Default canonical MiniApp category slug when omitted or blank.
pub const DEFAULT_MINIAPP_CATEGORY: &str = "productivity";

/// Canonical `(slug, Chinese display label)` pairs for Fabushi MiniApps (unifying Games as `"game"`).
pub const CANONICAL_MINIAPP_CATEGORIES: &[(&str, &str)] = &[
    ("game", "游戏"),
    ("tool", "工具"),
    ("productivity", "效率"),
    ("ai", "AI 助手"),
    ("entertainment", "娱乐"),
    ("education", "教育"),
    ("reference", "参考"),
    ("social", "社交"),
    ("finance", "金融"),
    ("commerce", "商业"),
    ("lifestyle", "生活"),
    ("developer", "开发"),
];

/// Normalizes a raw MiniApp category string (EN/CN aliases, casing, whitespace) to its canonical slug.
///
/// - Empty input falls back to `"productivity"` (preserving existing defaults).
/// - Game aliases (`game`, `games`, `gaming`, `arcade`, `puzzle`, `minigame`, `mini-game`,
///   `mini_game`, `游戏`, `小游戏`) normalize to `"game"`.
/// - Tool aliases (`tool`, `tools`, `utility`, `utilities`, `工具`, `实用工具`) normalize to `"tool"`.
/// - Unknown non-empty slugs are returned trimmed & lowercased (preserving custom slugs such as
///   `__bot_inline_webapp__` or `wellness`).
pub fn normalize_miniapp_category(raw: &str) -> String {
    let trimmed = raw.trim().to_lowercase();
    if trimmed.is_empty() {
        return DEFAULT_MINIAPP_CATEGORY.to_string();
    }
    match trimmed.as_str() {
        "game" | "games" | "gaming" | "arcade" | "puzzle" | "minigame" | "mini-game"
        | "mini_game" | "游戏" | "小游戏" => "game".to_string(),
        "tool" | "tools" | "utility" | "utilities" | "工具" | "实用工具" => "tool".to_string(),
        "productivity" | "效率" => "productivity".to_string(),
        "ai" | "ai 助手" | "ai助手" => "ai".to_string(),
        "entertainment" | "娱乐" => "entertainment".to_string(),
        "education" | "教育" => "education".to_string(),
        "reference" | "参考" => "reference".to_string(),
        "social" | "社交" => "social".to_string(),
        "finance" | "金融" => "finance".to_string(),
        "commerce" | "商业" | "电商" => "commerce".to_string(),
        "lifestyle" | "生活" => "lifestyle".to_string(),
        "developer" | "开发" => "developer".to_string(),
        _ => trimmed,
    }
}

/// Returns `true` when `raw` normalizes to the canonical `"game"` MiniApp category.
pub fn is_game_miniapp_category(raw: &str) -> bool {
    normalize_miniapp_category(raw) == "game"
}

/// Returns `true` when `item_category` matches `filter_category` under canonical normalization.
///
/// Blank, `"all"`, or `"全部"` filters match every category.
pub fn miniapp_category_matches_filter(item_category: &str, filter_category: &str) -> bool {
    let filter_trimmed = filter_category.trim().to_lowercase();
    if filter_trimmed.is_empty() || matches!(filter_trimmed.as_str(), "all" | "全部") {
        return true;
    }
    normalize_miniapp_category(item_category) == normalize_miniapp_category(&filter_trimmed)
}

/// Returns the Chinese storefront display label for a MiniApp category, defaulting to `"应用"`.
pub fn miniapp_category_display_label(raw: &str) -> &'static str {
    let normalized = normalize_miniapp_category(raw);
    for &(slug, label) in CANONICAL_MINIAPP_CATEGORIES {
        if slug == normalized {
            return label;
        }
    }
    "应用"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_all_canonical_aliases_and_preserves_custom_slugs() {
        assert_eq!(normalize_miniapp_category(""), "productivity");
        assert_eq!(normalize_miniapp_category(" \t "), "productivity");

        for alias in [
            "game",
            "Games",
            "GAMING",
            "arcade",
            "puzzle",
            "minigame",
            "mini-game",
            "mini_game",
            "游戏",
            "小游戏",
        ] {
            assert_eq!(normalize_miniapp_category(alias), "game");
            assert!(is_game_miniapp_category(alias));
            assert_eq!(miniapp_category_display_label(alias), "游戏");
            assert!(miniapp_category_matches_filter(alias, "game"));
            assert!(miniapp_category_matches_filter("game", alias));
        }

        for alias in ["tool", "tools", "utility", "UTILITIES", "工具", "实用工具"] {
            assert_eq!(normalize_miniapp_category(alias), "tool");
            assert!(!is_game_miniapp_category(alias));
            assert_eq!(miniapp_category_display_label(alias), "工具");
        }

        for (raw, expected_slug, expected_label) in [
            ("效率", "productivity", "效率"),
            ("AI", "ai", "AI 助手"),
            ("AI 助手", "ai", "AI 助手"),
            ("娱乐", "entertainment", "娱乐"),
            ("教育", "education", "教育"),
            ("参考", "reference", "参考"),
            ("社交", "social", "社交"),
            ("金融", "finance", "金融"),
            ("商业", "commerce", "商业"),
            ("电商", "commerce", "商业"),
            ("生活", "lifestyle", "生活"),
            ("开发", "developer", "开发"),
        ] {
            assert_eq!(normalize_miniapp_category(raw), expected_slug);
            assert_eq!(miniapp_category_display_label(raw), expected_label);
        }

        assert_eq!(normalize_miniapp_category("Wellness"), "wellness");
        assert_eq!(
            normalize_miniapp_category("__bot_inline_webapp__"),
            "__bot_inline_webapp__"
        );
        assert_eq!(miniapp_category_display_label("wellness"), "应用");
        assert!(miniapp_category_matches_filter("game", ""));
        assert!(miniapp_category_matches_filter("game", "ALL"));
        assert!(miniapp_category_matches_filter("game", "全部"));
        assert!(!miniapp_category_matches_filter("game", "finance"));
        assert_eq!(CANONICAL_MINIAPP_CATEGORIES.len(), 12);
    }
}
