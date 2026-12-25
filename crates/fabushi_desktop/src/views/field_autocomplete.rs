//! Canonical unified Field Autocomplete facade (`OC-F33`).
//!
//! Single-implementation bridge over [`crate::views::composer::field_autocomplete`] and
//! [`crate::views::composer::workspace_mention`] (zero duplicate autocomplete engines):
//! exposes [`FieldAutocomplete`], [`WorkspaceMention`], [`MentionKind`],
//! [`WorkspaceMentionProvider`], and [`DynamicSlashRegistry`] under `views::field_autocomplete`.

pub use crate::views::composer::field_autocomplete::{
    AutocompleteChooseMethod, AutocompleteType, BotCommandRow, FieldAutocomplete, HashtagRow,
    MentionRow, StickerRow, K_EPHEMERAL_HINT_HOVER_DELAY,
};
pub use crate::views::composer::workspace_mention::{
    builtin_slash_commands, detect_prompt_mode, discover_workspace_commands,
    is_ignored_workspace_dir, parse_command_markdown, parse_defensive_frontmatter,
    parse_direct_shell_input, validate_workspace_relative_path, DirectShellRequest,
    DynamicSlashCommand, DynamicSlashRegistry, McpPromptSpec, MentionKind, ParsedDirectShell,
    PromptMode, ShellExecOutcome, SlashCommandSource, WorkspaceMention, WorkspaceMentionMatch,
    WorkspaceMentionProvider, DEFAULT_DIRECT_SHELL_TIMEOUT_MS, FABUSHI_BUILTIN_SLASH_COMMANDS,
    WORKSPACE_IGNORED_DIRS,
};

/// Queries the unified [`FieldAutocomplete`] engine for `@` workspace fuzzy matches
/// (`File`, `Directory`, `Agent`, `Skill`, `Session`) without duplicating provider state.
pub fn query_workspace_mentions<'a>(
    autocomplete: &'a mut FieldAutocomplete,
    raw_query: &str,
) -> &'a [WorkspaceMentionMatch] {
    autocomplete.filter = raw_query.trim().trim_start_matches('@').to_lowercase();
    autocomplete.apply_workspace_mention_filter();
    &autocomplete.workspace_mention_rows
}

/// Resolves the active `@` workspace mention token at `index` from the unified engine.
pub fn choose_workspace_mention_token(
    autocomplete: &FieldAutocomplete,
    index: usize,
) -> Option<(MentionKind, String)> {
    autocomplete
        .workspace_mention_rows
        .get(index)
        .map(|m| (m.item.kind, m.item.insert_token.clone()))
}

/// Queries the unified [`FieldAutocomplete`] engine for dynamic `/` command matches
/// (built-in Fabushi commands, `.fabushi`/`.opencode` Markdown commands, and MCP prompts)
/// without duplicating registry state.
pub fn query_dynamic_slash_commands<'a>(
    autocomplete: &'a mut FieldAutocomplete,
    raw_query: &str,
) -> &'a [DynamicSlashCommand] {
    autocomplete.filter = raw_query.trim().trim_start_matches('/').to_lowercase();
    autocomplete.apply_dynamic_slash_filter();
    &autocomplete.dynamic_slash_rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::TypeId;

    #[std::prelude::v1::test]
    fn views_field_autocomplete_is_single_canonical_composer_engine() {
        assert_eq!(
            TypeId::of::<FieldAutocomplete>(),
            TypeId::of::<crate::views::composer::field_autocomplete::FieldAutocomplete>()
        );
        let mut ac = FieldAutocomplete::new();
        ac.set_dynamic_slash_enabled(true);
        let matches = query_dynamic_slash_commands(&mut ac, "/bill");
        assert!(matches.iter().any(|c| c.slash_name == "/billing"));
    }
}
