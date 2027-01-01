pub const MAX_FULL_NAME_LENGTH: usize = 200;

pub fn normalize_sand_user_full_name(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let clamped = normalized.chars().take(MAX_FULL_NAME_LENGTH).collect::<String>();
    (!clamped.is_empty()).then_some(clamped)
}

