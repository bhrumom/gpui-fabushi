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
