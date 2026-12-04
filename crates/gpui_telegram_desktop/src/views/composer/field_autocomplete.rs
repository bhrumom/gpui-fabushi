//! Field Autocomplete for Mentions (@), Hashtags (#), Bot Commands (/), and Stickers
//!
//! Upstream C++ Reference:
//! - `Telegram/SourceFiles/chat_helpers/field_autocomplete.h:L1-L222`
//! - `Telegram/SourceFiles/chat_helpers/field_autocomplete.cpp:L1-L2163`
//! - `Telegram/SourceFiles/chat_helpers/field_autocomplete.cpp:L66` (`kEphemeralHintHoverDelay`)
//! - `Telegram/SourceFiles/chat_helpers/field_autocomplete.cpp:L404-L417` (Trigger parsing)
//! - `Telegram/SourceFiles/chat_helpers/field_autocomplete.cpp:L1530-L1562` (`moveSel` navigation math)
//!
//! Subsystem: chat_helpers, Feature: TCG-N11

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use super::workspace_mention::{
    DynamicSlashCommand, DynamicSlashRegistry, McpPromptSpec, WorkspaceMention,
    WorkspaceMentionMatch, WorkspaceMentionProvider,
};

pub const K_EPHEMERAL_HINT_HOVER_DELAY: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocompleteType {
    Mentions,
    Hashtags,
    BotCommands,
    Stickers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocompleteChooseMethod {
    ByEnter,
    ByTab,
    ByClick,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MentionRow {
    pub user_id: u64,
    pub username: String,
    pub name: String,
    pub is_bot: bool,
    pub avatar_seed: Option<String>,
    pub avatar_shape: Option<String>,
    pub avatar_color: Option<String>,
}

impl MentionRow {
    pub fn new(
        user_id: u64,
        username: impl Into<String>,
        name: impl Into<String>,
        is_bot: bool,
    ) -> Self {
        Self {
            user_id,
            username: username.into(),
            name: name.into(),
            is_bot,
            avatar_seed: None,
            avatar_shape: None,
            avatar_color: None,
        }
    }

    pub fn with_avatar(
        mut self,
        seed: Option<String>,
        shape: Option<String>,
        color: Option<String>,
    ) -> Self {
        self.avatar_seed = seed;
        self.avatar_shape = shape;
        self.avatar_color = color;
        self
    }

    pub fn is_everyone(&self) -> bool {
        let u = self.username.trim().trim_start_matches('@');
        u.eq_ignore_ascii_case("everyone") || u.eq_ignore_ascii_case("all")
    }

    /// Default role badge label used when no explicit role override is registered on `FieldAutocomplete`.
    pub fn default_role_hint(&self) -> &'static str {
        if self.is_everyone() {
            "所有人"
        } else if self.is_bot {
            "AI Bot"
        } else {
            "成员"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashtagRow {
    pub tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotCommandRow {
    pub command: String,
    pub description: String,
    pub bot_user_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickerRow {
    pub document_id: u64,
    pub emoji: String,
}

/// Field Autocomplete controller managing popups for `@user`/`@workspace`, `#hashtag`,
/// `/command` (including dynamic `.fabushi`/`.opencode` Markdown & MCP prompts), and stickers.
/// Target symbol in ledger: `FieldAutocomplete`.
#[derive(Debug, Clone)]
pub struct FieldAutocomplete {
    pub is_open: bool,
    pub autocomplete_type: AutocompleteType,
    pub filter: String,
    pub selected_index: i32,
    pub stickers_per_row: usize,

    pub mention_rows: Vec<MentionRow>,
    pub all_mention_candidates: Vec<MentionRow>,
    pub mention_role_hints: HashMap<String, String>,
    pub hashtag_rows: Vec<HashtagRow>,
    pub bot_command_rows: Vec<BotCommandRow>,
    pub sticker_rows: Vec<StickerRow>,

    pub workspace_mentions_enabled: bool,
    pub workspace_provider: WorkspaceMentionProvider,
    pub workspace_mention_rows: Vec<WorkspaceMentionMatch>,
    pub dynamic_slash_enabled: bool,
    pub dynamic_slash_registry: DynamicSlashRegistry,
    pub dynamic_slash_rows: Vec<DynamicSlashCommand>,
}

impl Default for FieldAutocomplete {
    fn default() -> Self {
        Self {
            is_open: false,
            autocomplete_type: AutocompleteType::Mentions,
            filter: String::new(),
            selected_index: -1,
            stickers_per_row: 5,
            mention_rows: Vec::new(),
            all_mention_candidates: Vec::new(),
            mention_role_hints: HashMap::new(),
            hashtag_rows: Vec::new(),
            bot_command_rows: Vec::new(),
            sticker_rows: Vec::new(),
            workspace_mentions_enabled: false,
            workspace_provider: WorkspaceMentionProvider::new(),
            workspace_mention_rows: Vec::new(),
            dynamic_slash_enabled: false,
            dynamic_slash_registry: DynamicSlashRegistry::new(),
            dynamic_slash_rows: Vec::new(),
        }
    }
}

impl FieldAutocomplete {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enables or disables `@` workspace fuzzy mention completion (`File`/`Directory`/`Agent`/`Skill`/`Session`).
    pub fn set_workspace_mentions_enabled(&mut self, enabled: bool) {
        self.workspace_mentions_enabled = enabled;
        if !enabled {
            self.workspace_mention_rows.clear();
        }
    }

    /// Enables or disables unified dynamic `/` command completion in `FieldAutocomplete`.
    pub fn set_dynamic_slash_enabled(&mut self, enabled: bool) {
        self.dynamic_slash_enabled = enabled;
        if !enabled {
            self.dynamic_slash_rows.clear();
        }
    }

    /// Scans `root` for `@` workspace files/dirs/agents/skills and discovers custom
    /// `.fabushi/commands/*.md` & `.opencode/commands/*.md` slash commands.
    pub fn set_workspace_root(&mut self, root: impl Into<PathBuf>) -> (usize, usize) {
        let root_path = root.into();
        let files_indexed = self.workspace_provider.scan_workspace(&root_path);
        let commands_discovered = self.dynamic_slash_registry.discover_commands(&root_path);
        self.workspace_mentions_enabled = true;
        self.dynamic_slash_enabled = true;
        (files_indexed, commands_discovered)
    }

    pub fn set_workspace_agents(&mut self, agents: Vec<WorkspaceMention>) {
        self.workspace_provider.set_agents(agents);
    }

    pub fn set_workspace_skills(&mut self, skills: Vec<WorkspaceMention>) {
        self.workspace_provider.set_skills(skills);
    }

    pub fn set_workspace_sessions(&mut self, sessions: Vec<WorkspaceMention>) {
        self.workspace_provider.set_sessions(sessions);
    }

    pub fn register_mcp_prompts(&mut self, prompts: Vec<McpPromptSpec>) {
        self.dynamic_slash_registry.set_mcp_prompts(prompts);
    }

    pub fn apply_workspace_mention_filter(&mut self) {
        if !self.workspace_mentions_enabled {
            self.workspace_mention_rows.clear();
            return;
        }
        self.workspace_mention_rows = self.workspace_provider.search_fuzzy(&self.filter, 24);
    }

    pub fn apply_dynamic_slash_filter(&mut self) {
        if !self.dynamic_slash_enabled {
            self.dynamic_slash_rows.clear();
            return;
        }
        self.dynamic_slash_rows = self
            .dynamic_slash_registry
            .search_fuzzy(&self.filter, 24)
            .into_iter()
            .map(|(cmd, _)| cmd)
            .collect();
    }

    /// Populates the authoritative `@mention` candidate roster for the active chat/group,
    /// deduplicating by lowercase username (and non-zero `user_id`) and immediately refreshing
    /// the filtered visible list.
    pub fn set_mention_candidates(&mut self, rows: Vec<MentionRow>) {
        let pairs: Vec<(MentionRow, Option<String>)> =
            rows.into_iter().map(|r| (r, None)).collect();
        self.set_mention_candidates_with_roles(pairs);
    }

    /// Populates the `@mention` candidate roster along with optional custom role hints
    /// (e.g. `"AI Bot"`, `"所有人"`, `"群主"`, `"管理员"`, `"成员"`).
    pub fn set_mention_candidates_with_roles(&mut self, rows: Vec<(MentionRow, Option<String>)>) {
        let mut seen_usernames: HashSet<String> = HashSet::new();
        let mut seen_ids: HashSet<u64> = HashSet::new();
        let mut deduped = Vec::with_capacity(rows.len());
        self.mention_role_hints.clear();

        for (mut row, role_hint) in rows {
            let clean_un = row.username.trim().trim_start_matches('@').to_string();
            if clean_un.is_empty() && row.name.trim().is_empty() {
                continue;
            }
            let key = clean_un.to_ascii_lowercase();
            if !key.is_empty() && !seen_usernames.insert(key.clone()) {
                continue;
            }
            if row.user_id > 0 && !seen_ids.insert(row.user_id) {
                continue;
            }
            row.username = clean_un;
            if let Some(hint) = role_hint.filter(|h| !h.trim().is_empty()) {
                if !key.is_empty() {
                    self.mention_role_hints.insert(key, hint);
                }
            }
            deduped.push(row);
        }

        self.all_mention_candidates = deduped;
        self.apply_mention_filter();
    }

    /// Resolves the role badge label for `row` (`"所有人"`, `"AI Bot"`, `"成员"`, or custom hint).
    pub fn role_hint_for(&self, row: &MentionRow) -> String {
        let key = row.username.trim().trim_start_matches('@').to_ascii_lowercase();
        if let Some(custom) = self.mention_role_hints.get(&key) {
            return custom.clone();
        }
        row.default_role_hint().to_string()
    }

    fn apply_mention_filter(&mut self) {
        if self.all_mention_candidates.is_empty() {
            return;
        }
        let q = self.filter.trim().to_ascii_lowercase();
        if q.is_empty() {
            self.mention_rows = self.all_mention_candidates.clone();
            return;
        }
        let mut prefix_matches = Vec::new();
        let mut substr_matches = Vec::new();
        for row in &self.all_mention_candidates {
            let uname_lower = row.username.to_ascii_lowercase();
            let name_lower = row.name.to_ascii_lowercase();
            let role_lower = self.role_hint_for(row).to_ascii_lowercase();
            if uname_lower.starts_with(&q) || name_lower.starts_with(&q) {
                prefix_matches.push(row.clone());
            } else if uname_lower.contains(&q)
                || name_lower.contains(&q)
                || role_lower.contains(&q)
            {
                substr_matches.push(row.clone());
            }
        }
        prefix_matches.extend(substr_matches);
        self.mention_rows = prefix_matches;
    }

    pub fn row_count(&self) -> usize {
        match self.autocomplete_type {
            AutocompleteType::Mentions => {
                if !self.mention_rows.is_empty() {
                    self.mention_rows.len()
                } else if self.workspace_mentions_enabled {
                    self.workspace_mention_rows.len()
                } else {
                    0
                }
            }
            AutocompleteType::Hashtags => self.hashtag_rows.len(),
            AutocompleteType::BotCommands => {
                if !self.bot_command_rows.is_empty() {
                    self.bot_command_rows.len()
                } else if self.dynamic_slash_enabled {
                    self.dynamic_slash_rows.len()
                } else {
                    0
                }
            }
            AutocompleteType::Stickers => self.sticker_rows.len(),
        }
    }

    /// Process input query from composer field. Directly maps `field_autocomplete.cpp:L404-L417`.
    pub fn show_filtered(&mut self, query: &str) {
        if query.is_empty() {
            self.hide();
            return;
        }

        let first = query.chars().next().unwrap_or('\0');
        let (kind, plain) = match first {
            '@' => (AutocompleteType::Mentions, &query[1..]),
            '#' => (AutocompleteType::Hashtags, &query[1..]),
            '/' => (AutocompleteType::BotCommands, &query[1..]),
            _ => {
                self.hide();
                return;
            }
        };

        self.autocomplete_type = kind;
        self.filter = plain.to_lowercase();
        match kind {
            AutocompleteType::Mentions => {
                self.apply_mention_filter();
                if self.workspace_mentions_enabled {
                    self.apply_workspace_mention_filter();
                }
            }
            AutocompleteType::BotCommands => {
                if self.dynamic_slash_enabled {
                    self.apply_dynamic_slash_filter();
                }
            }
            AutocompleteType::Hashtags | AutocompleteType::Stickers => {}
        }
        self.is_open = true;
        self.selected_index = if self.row_count() > 0 { 0 } else { -1 };
    }

    pub fn hide(&mut self) {
        self.is_open = false;
        self.filter.clear();
        self.selected_index = -1;
        self.workspace_mention_rows.clear();
        self.dynamic_slash_rows.clear();
    }

    /// Keyboard selection navigation math from `field_autocomplete.cpp:L1530-L1562`.
    pub fn move_selection(&mut self, key: &str) -> bool {
        let max_sel = self.row_count() as i32;
        if max_sel == 0 {
            return false;
        }

        let mut direction = match key {
            "Up" | "ArrowUp" => -1,
            "Down" | "ArrowDown" => 1,
            _ => 0,
        };

        if self.autocomplete_type == AutocompleteType::Stickers {
            if key == "Left" || key == "ArrowLeft" {
                direction = -1;
            } else if key == "Right" || key == "ArrowRight" {
                direction = 1;
            } else {
                direction *= self.stickers_per_row as i32;
            }
        }

        if direction == 0 {
            return false;
        }

        if self.selected_index < 0 || self.selected_index >= max_sel {
            if direction < -1 {
                let spr = self.stickers_per_row as i32;
                self.selected_index = ((max_sel - 1) / spr) * spr;
            } else if direction < 0 {
                self.selected_index = max_sel - 1;
            } else {
                self.selected_index = 0;
            }
            return self.selected_index >= 0 && self.selected_index < max_sel;
        }

        let next = self.selected_index + direction;
        if next < 0 || next >= max_sel {
            // Wrap or unselect
            self.selected_index = if next < 0 { max_sel - 1 } else { 0 };
        } else {
            self.selected_index = next;
        }

        true
    }

    /// Select chosen element at current index
    pub fn choose_selected(&self, _method: AutocompleteChooseMethod) -> Option<String> {
        if self.selected_index < 0 || self.selected_index as usize >= self.row_count() {
            return None;
        }

        let idx = self.selected_index as usize;
        match self.autocomplete_type {
            AutocompleteType::Mentions => {
                if !self.mention_rows.is_empty() {
                    let row = &self.mention_rows[idx];
                    Some(if !row.username.is_empty() {
                        format!("@{}", row.username)
                    } else {
                        row.name.clone()
                    })
                } else if self.workspace_mentions_enabled {
                    self.workspace_mention_rows
                        .get(idx)
                        .map(|m| m.item.insert_token.clone())
                } else {
                    None
                }
            }
            AutocompleteType::Hashtags => {
                Some(format!("#{}", self.hashtag_rows[idx].tag))
            }
            AutocompleteType::BotCommands => {
                if !self.bot_command_rows.is_empty() {
                    Some(format!("/{}", self.bot_command_rows[idx].command))
                } else if self.dynamic_slash_enabled {
                    self.dynamic_slash_rows
                        .get(idx)
                        .map(|c| c.slash_name.clone())
                } else {
                    None
                }
            }
            AutocompleteType::Stickers => {
                Some(format!("sticker:{}", self.sticker_rows[idx].document_id))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn field_autocomplete_integrates_workspace_mentions_and_dynamic_slash() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).expect("mkdir src");
        std::fs::write(root.join("src/main.rs"), "fn main() {}").expect("write main.rs");
        std::fs::create_dir_all(root.join(".opencode/commands")).expect("mkdir commands");
        std::fs::write(
            root.join(".opencode/commands/release.md"),
            "---\ndescription: Cut Fabushi release\n---\nRelease steps.",
        )
        .expect("write release.md");

        let mut ac = FieldAutocomplete::new();
        let (files, cmds) = ac.set_workspace_root(root);
        assert!(files >= 1);
        assert_eq!(cmds, 1);

        ac.show_filtered("@main");
        assert!(ac.is_open);
        assert!(ac.row_count() >= 1);
        let chosen = ac.choose_selected(AutocompleteChooseMethod::ByTab);
        assert!(chosen.as_deref().is_some_and(|s| s.contains("src/main.rs")));

        ac.show_filtered("/rel");
        assert!(ac.is_open);
        assert!(ac.dynamic_slash_rows.iter().any(|c| c.name == "release"));
        assert_eq!(
            ac.choose_selected(AutocompleteChooseMethod::ByEnter).as_deref(),
            Some("/release")
        );

        // Non-trigger `!cmd` still hides FieldAutocomplete cleanly
        ac.show_filtered("!cargo check");
        assert!(!ac.is_open);
    }
}
