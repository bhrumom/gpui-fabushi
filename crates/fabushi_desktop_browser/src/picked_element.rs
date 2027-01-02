//! Human-readable formatting and structured context handoff for browser-selected DOM elements.
//!
//! Keeps internal protocol tokens (`@e1`, `node#50`, raw CSS selectors, `backendNodeId`) out of
//! user-facing composer chips and chat bubbles while preserving full locator precision in a
//! separate agent-only context payload.

use bot_browser::engine::PickedElement;

/// Maximum number of selected browser elements attached to the floating dock at once.
pub const MAX_DOCK_PICKED_ELEMENTS: usize = 8;

/// A browser DOM element selected by the user and attached to the floating `BrowserDock`.
#[derive(Debug, Clone, PartialEq)]
pub struct DockPickedElement {
    pub element: PickedElement,
    pub page_url: String,
    pub page_title: String,
}

fn collapse_and_clip(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= max_chars {
        Some(collapsed)
    } else {
        let mut clipped: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        clipped = clipped.trim_end().to_string();
        clipped.push('…');
        Some(clipped)
    }
}

/// Returns true when `raw` is an internal placeholder or protocol symbol (such as `node#50`,
/// `@e1 (node #50)`, `<@e1 (node #50)>`, or generic tag-only fallback) that must never be shown
/// directly to end users as element content.
pub fn is_raw_node_placeholder(raw: &str) -> bool {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '<' | '>' | '(' | ')' | '"'));
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "element" | "div" | "span" | "generic" | "node") {
        return true;
    }
    if lower.starts_with("node#") || lower.starts_with("node #") {
        return true;
    }
    if lower.contains("(node #") || lower.contains("node#") {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("@e") {
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn strip_role_prefix<'a>(raw: &'a str, role: Option<&str>) -> &'a str {
    let trimmed = raw.trim();
    if let Some(r) = role.map(str::trim).filter(|r| !r.is_empty()) {
        if let Some(rest) = trimmed
            .strip_prefix(r)
            .and_then(|s| s.strip_prefix(':'))
            .map(str::trim)
        {
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    if let Some((prefix, rest)) = trimmed.split_once(':') {
        let p = prefix.trim().to_ascii_lowercase();
        if matches!(
            p.as_str(),
            "button"
                | "link"
                | "textbox"
                | "searchbox"
                | "password"
                | "combobox"
                | "checkbox"
                | "radio"
                | "switch"
                | "heading"
                | "img"
                | "image"
                | "video"
                | "audio"
                | "tab"
                | "menuitem"
                | "dialog"
                | "navigation"
                | "form"
                | "table"
                | "list"
                | "listitem"
                | "label"
                | "text"
                | "file_input"
        ) && !rest.trim().is_empty()
        {
            return rest.trim();
        }
    }
    trimmed
}

fn extract_readable_attr_from_selector(selector: &str) -> Option<String> {
    for attr in ["aria-label=\"", "placeholder=\"", "alt=\"", "title=\""] {
        if let Some(idx) = selector.find(attr) {
            let after = &selector[idx + attr.len()..];
            if let Some(end) = after.find('"') {
                let val = after[..end].replace("\\\"", "\"").replace("\\\\", "\\");
                if !is_raw_node_placeholder(&val) {
                    if let Some(clean) = collapse_and_clip(&val, 80) {
                        return Some(clean);
                    }
                }
            }
        }
    }
    None
}

fn infer_tag_from_selector(selector: &str) -> Option<&str> {
    let tail = selector.rsplit('>').next()?.trim();
    if tail.is_empty() || tail.starts_with('#') || tail.starts_with('.') || tail.starts_with('[') {
        return None;
    }
    let tag: &str = tail
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .filter(|s| !s.is_empty())?;
    if tag.eq_ignore_ascii_case("node") {
        return None;
    }
    Some(tag)
}

/// Maps a semantic ARIA role or HTML tag name to a natural user-facing category name.
pub fn localized_element_kind(
    role: Option<&str>,
    selector: &str,
    has_readable_text: bool,
    is_zh: bool,
) -> &'static str {
    let raw_key = role
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| infer_tag_from_selector(selector))
        .unwrap_or("")
        .to_ascii_lowercase();

    match raw_key.as_str() {
        "button" => {
            if is_zh { "按钮" } else { "Button" }
        }
        "link" | "a" => {
            if is_zh { "链接" } else { "Link" }
        }
        "password" => {
            if is_zh { "密码框" } else { "Password" }
        }
        "searchbox" => {
            if is_zh { "搜索框" } else { "Search" }
        }
        "textbox" | "input" | "textarea" => {
            if is_zh { "输入框" } else { "Input" }
        }
        "combobox" | "listbox" | "select" => {
            if is_zh { "下拉框" } else { "Dropdown" }
        }
        "checkbox" => {
            if is_zh { "复选框" } else { "Checkbox" }
        }
        "radio" => {
            if is_zh { "单选框" } else { "Radio" }
        }
        "switch" => {
            if is_zh { "开关" } else { "Switch" }
        }
        "file_input" => {
            if is_zh { "文件上传" } else { "File upload" }
        }
        "heading" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            if is_zh { "标题" } else { "Heading" }
        }
        "img" | "image" | "svg" | "picture" => {
            if is_zh { "图片" } else { "Image" }
        }
        "video" => {
            if is_zh { "视频" } else { "Video" }
        }
        "audio" => {
            if is_zh { "音频" } else { "Audio" }
        }
        "tab" => {
            if is_zh { "标签页" } else { "Tab" }
        }
        "menuitem" | "option" => {
            if is_zh { "选项" } else { "Option" }
        }
        "dialog" | "alertdialog" => {
            if is_zh { "弹窗" } else { "Dialog" }
        }
        "navigation" | "nav" => {
            if is_zh { "导航" } else { "Navigation" }
        }
        "form" => {
            if is_zh { "表单" } else { "Form" }
        }
        "table" => {
            if is_zh { "表格" } else { "Table" }
        }
        "list" | "ul" | "ol" => {
            if is_zh { "列表" } else { "List" }
        }
        "listitem" | "li" => {
            if is_zh { "列表项" } else { "List item" }
        }
        "text" | "label" | "p" | "span" | "strong" | "em" | "code" | "blockquote" => {
            if is_zh { "文本" } else { "Text" }
        }
        _ => {
            if has_readable_text {
                if is_zh { "文本" } else { "Text" }
            } else if is_zh {
                "页面元素"
            } else {
                "Page element"
            }
        }
    }
}

/// Extracts the cleanest human-understandable text/name from a [`PickedElement`], rejecting any
/// internal placeholder syntax (`node#50`, `@e1 (node #50)`, etc.).
pub fn human_readable_element_text(el: &PickedElement, max_chars: usize) -> Option<String> {
    let candidates = [
        el.name.as_deref(),
        el.text.as_deref(),
        Some(strip_role_prefix(&el.label, el.role.as_deref())),
    ];
    for candidate in candidates.into_iter().flatten() {
        let trimmed = candidate.trim();
        if trimmed.is_empty() || is_raw_node_placeholder(trimmed) {
            continue;
        }
        if let Some(clean) = collapse_and_clip(trimmed, max_chars) {
            return Some(clean);
        }
    }
    extract_readable_attr_from_selector(&el.selector)
        .and_then(|s| collapse_and_clip(&s, max_chars))
}

/// Formats `(kind_badge, optional_content_preview)` for a removable chip in the floating dock.
pub fn format_picked_element_chip(el: &PickedElement, is_zh: bool) -> (String, Option<String>) {
    let preview = human_readable_element_text(el, 32);
    let kind = localized_element_kind(el.role.as_deref(), &el.selector, preview.is_some(), is_zh);
    (kind.to_string(), preview)
}

/// Formats a single element into a natural inline description for chat bubbles and status notices.
pub fn format_picked_element_inline(el: &PickedElement, is_zh: bool) -> String {
    let preview = human_readable_element_text(el, 64);
    let kind = localized_element_kind(el.role.as_deref(), &el.selector, preview.is_some(), is_zh);
    match preview {
        Some(text) if is_zh => format!("{kind}「{text}」"),
        Some(text) => format!("{kind} \"{text}\""),
        None => kind.to_string(),
    }
}

/// Formats a transient status notice after picking an element.
pub fn format_picked_element_status_banner(el: &PickedElement, is_zh: bool) -> String {
    let desc = format_picked_element_inline(el, is_zh);
    if is_zh {
        format!("已选择：{desc}")
    } else {
        format!("Selected: {desc}")
    }
}

/// Builds `(user_visible_message, optional_agent_context)` when submitting from `BrowserDock`.
///
/// - `user_visible_message` is displayed in the chat bubble and contains ONLY human-readable
///   descriptions (never raw `@e1 (node #50)` or `node#50` symbols).
/// - `optional_agent_context` is silently appended to the AI agent prompt so browser automation
///   tools still receive exact selectors, roles, text, bounding rectangles, and `backendNodeId`.
pub fn build_dock_submission(
    draft: &str,
    picked: &[DockPickedElement],
    is_zh: bool,
) -> Option<(String, Option<String>)> {
    let trimmed_draft = draft.trim();
    if trimmed_draft.is_empty() && picked.is_empty() {
        return None;
    }
    if picked.is_empty() {
        return Some((trimmed_draft.to_string(), None));
    }

    let descriptions: Vec<String> = picked
        .iter()
        .map(|item| format_picked_element_inline(&item.element, is_zh))
        .collect();
    let header = if is_zh {
        format!("已选页面元素：{}", descriptions.join("、"))
    } else if descriptions.len() == 1 {
        format!("Selected element: {}", descriptions[0])
    } else {
        format!("Selected elements: {}", descriptions.join(", "))
    };

    let display_text = if trimmed_draft.is_empty() {
        header
    } else {
        format!("{header}\n{trimmed_draft}")
    };

    let mut ctx_lines = Vec::with_capacity(picked.len() + 3);
    ctx_lines.push("[Browser Selected Elements]".to_string());
    if let Some(first) = picked.first() {
        let title = first.page_title.trim();
        let url = first.page_url.trim();
        match (title.is_empty(), url.is_empty()) {
            (false, false) => ctx_lines.push(format!("Page: {title} ({url})")),
            (true, false) => ctx_lines.push(format!("Page: {url}")),
            (false, true) => ctx_lines.push(format!("Page: {title}")),
            (true, true) => {}
        }
    }
    for (idx, item) in picked.iter().enumerate() {
        let el = &item.element;
        let mut parts = Vec::new();
        if !el.eref.trim().is_empty() {
            parts.push(format!("ref={}", el.eref.trim()));
        }
        if let Some(role) = el.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            parts.push(format!("role={role}"));
        }
        if let Some(name) = el
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_raw_node_placeholder(s))
        {
            parts.push(format!("name={name:?}"));
        }
        if let Some(text) = el
            .text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_raw_node_placeholder(s))
        {
            if el.name.as_deref().map(str::trim) != Some(text) {
                parts.push(format!("text={text:?}"));
            }
        }
        let sel = el.selector.trim();
        if !sel.is_empty() && !is_raw_node_placeholder(sel) {
            parts.push(format!("selector={sel:?}"));
        }
        if el.rect[2] > 0.0 || el.rect[3] > 0.0 {
            parts.push(format!(
                "rect=[{:.0},{:.0},{:.0},{:.0}]",
                el.rect[0], el.rect[1], el.rect[2], el.rect[3]
            ));
        }
        if el.backend_node_id > 0 {
            parts.push(format!("backendNodeId={}", el.backend_node_id));
        }
        ctx_lines.push(format!("{}. {}", idx + 1, parts.join(" ")));
    }

    Some((display_text, Some(ctx_lines.join("\n"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_button() -> PickedElement {
        PickedElement {
            tab_id: 1,
            eref: "@e1".to_string(),
            backend_node_id: 50,
            selector: "button[data-provider=\"google\"]".to_string(),
            label: "button: 使用 Google 账户继续".to_string(),
            role: Some("button".to_string()),
            name: Some("使用 Google 账户继续".to_string()),
            text: Some("使用 Google 账户继续".to_string()),
            rect: [400.0, 260.0, 320.0, 44.0],
        }
    }

    fn legacy_raw_node_pick() -> PickedElement {
        PickedElement {
            tab_id: 1,
            eref: "@e1".to_string(),
            backend_node_id: 50,
            selector: "node#50".to_string(),
            label: "@e1 (node #50)".to_string(),
            role: None,
            name: None,
            text: None,
            rect: [0.0; 4],
        }
    }

    #[test]
    fn raw_node_placeholders_are_detected_and_never_shown() {
        assert!(is_raw_node_placeholder("node#50"));
        assert!(is_raw_node_placeholder("@e1 (node #50)"));
        assert!(is_raw_node_placeholder("<@e1 (node #50)>"));
        assert!(is_raw_node_placeholder("@e2"));
        assert!(!is_raw_node_placeholder("使用 Google 账户继续"));
        assert!(!is_raw_node_placeholder("电子邮箱地址"));

        let legacy = legacy_raw_node_pick();
        let (kind_zh, preview_zh) = format_picked_element_chip(&legacy, true);
        assert_eq!(kind_zh, "页面元素");
        assert_eq!(preview_zh, None);

        let inline_zh = format_picked_element_inline(&legacy, true);
        assert_eq!(inline_zh, "页面元素");
        assert!(!inline_zh.contains("node#"));
        assert!(!inline_zh.contains("@e1"));
    }

    #[test]
    fn button_and_input_render_human_readable_chips_zh_and_en() {
        let btn = sample_button();
        assert_eq!(
            format_picked_element_chip(&btn, true),
            ("按钮".to_string(), Some("使用 Google 账户继续".to_string()))
        );
        assert_eq!(
            format_picked_element_inline(&btn, true),
            "按钮「使用 Google 账户继续」"
        );
        assert_eq!(
            format_picked_element_inline(&btn, false),
            "Button \"使用 Google 账户继续\""
        );

        let email = PickedElement {
            tab_id: 1,
            eref: "@e2".to_string(),
            backend_node_id: 62,
            selector: "#email-input".to_string(),
            label: "textbox: 电子邮箱地址".to_string(),
            role: Some("textbox".to_string()),
            name: Some("电子邮箱地址".to_string()),
            text: Some("电子邮箱地址".to_string()),
            rect: [400.0, 420.0, 320.0, 48.0],
        };
        assert_eq!(
            format_picked_element_chip(&email, true),
            ("输入框".to_string(), Some("电子邮箱地址".to_string()))
        );
    }

    #[test]
    fn dock_submission_separates_clean_user_text_from_agent_locators() {
        let picked = vec![DockPickedElement {
            element: sample_button(),
            page_url: "https://chatgpt.com/auth/login".to_string(),
            page_title: "ChatGPT".to_string(),
        }];
        let (display, ctx) = build_dock_submission("帮我点击这个按钮", &picked, true).unwrap();
        assert_eq!(
            display,
            "已选页面元素：按钮「使用 Google 账户继续」\n帮我点击这个按钮"
        );
        assert!(!display.contains("node#50"));
        assert!(!display.contains("@e1"));
        assert!(!display.contains("data-provider"));

        let ctx = ctx.expect("agent context must be populated");
        assert!(ctx.contains("[Browser Selected Elements]"));
        assert!(ctx.contains("https://chatgpt.com/auth/login"));
        assert!(ctx.contains("role=button"));
        assert!(ctx.contains("button[data-provider=\\\"google\\\"]"));
        assert!(ctx.contains("backendNodeId=50"));
    }

    #[test]
    fn dock_submission_allows_sending_selected_elements_with_empty_draft() {
        let picked = vec![DockPickedElement {
            element: sample_button(),
            page_url: "https://chatgpt.com/auth/login".to_string(),
            page_title: "ChatGPT".to_string(),
        }];
        let (display, ctx) = build_dock_submission("   ", &picked, false).unwrap();
        assert_eq!(display, "Selected element: Button \"使用 Google 账户继续\"");
        assert!(ctx.is_some());
    }
}
