//! Two-tier progressive tool catalog (`FabushiToolCatalog`) with Okapi BM25 discovery.
//!
//! Solves full-schema context bloat (122+ built-in & external MCP tools):
//! - **Tier 1 (`DirectCore` + active `DirectScene` + meta-tools + hydrated)**: full JSON
//!   schemas injected into the model request (`tool_search`, `tool_describe`, `tool_call`,
//!   ~16 core high-frequency tools, and active scene tools).
//! - **Tier 2 (`Deferred`)**: exposed only as compact `(name, short_summary, source, tags)`
//!   directory entries with zero JSON schema overhead until retrieved via BM25 `search`
//!   and `describe`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use super::bm25::Bm25InvertedIndex;

pub const META_TOOL_SEARCH: &str = "tool_search";
pub const META_TOOL_DESCRIBE: &str = "tool_describe";
pub const META_TOOL_CALL: &str = "tool_call";
pub const MINIAPP_SCENE_NAME: &str = "miniapp";

/// Errors returned by [`FabushiToolCatalog`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CatalogError {
    #[error("tool name cannot be empty")]
    EmptyName,
    #[error("tool `{name}` is reserved for built-in progressive discovery meta-tools")]
    ReservedMetaTool { name: String },
    #[error("tool `{name}` is already registered")]
    DuplicateTool { name: String },
}

/// Exposure tier controlling whether a tool's full schema is injected upfront or deferred.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolExposureTier {
    /// Always injected with full JSON schema.
    DirectCore,
    /// Injected with full JSON schema only when `scene` is active; otherwise deferred.
    DirectScene { scene: String },
    /// Exposed only in the compact directory until discovered via `tool_search`/`tool_describe`.
    Deferred,
}

/// Provenance of a registered tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolSource {
    Builtin,
    Mcp {
        server_id: String,
    },
    MiniApp {
        bot_username: String,
        short_name: String,
    },
}

impl ToolSource {
    /// Returns a compact canonical provenance label (`builtin`, `mcp:<id>`, `miniapp:@<bot>/<short>`).
    pub fn label(&self) -> String {
        match self {
            Self::Builtin => "builtin".to_string(),
            Self::Mcp { server_id } => format!("mcp:{server_id}"),
            Self::MiniApp {
                bot_username,
                short_name,
            } => format!("miniapp:@{bot_username}/{short_name}"),
        }
    }
}

/// Full tool registration record stored inside [`FabushiToolCatalog`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub short_summary: String,
    pub description: String,
    pub parameters_schema: Value,
    pub tags: Vec<String>,
    pub tier: ToolExposureTier,
    pub source: ToolSource,
    pub concurrency_safe: bool,
}

/// Full schema payload injected for Tier-1 (direct or hydrated) tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectToolSchema {
    pub name: String,
    pub description: String,
    pub parameters_schema: Value,
    pub source: ToolSource,
    pub concurrency_safe: bool,
}

/// Compact Tier-2 directory entry (strictly omits `parameters_schema`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredToolSummary {
    pub name: String,
    pub short_summary: String,
    pub source: ToolSource,
    pub tags: Vec<String>,
}

/// Two-tier payload emitted for a single LLM turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolPromptPayload {
    pub direct_schemas: Vec<DirectToolSchema>,
    pub deferred_directory: Vec<DeferredToolSummary>,
    pub total_registered: usize,
    pub injected_schema_count: usize,
    pub deferred_count: usize,
}

impl ToolPromptPayload {
    /// Renders the compact deferred tool directory for system-prompt inclusion.
    pub fn render_deferred_directory_prompt(&self) -> String {
        if self.deferred_directory.is_empty() {
            return String::new();
        }
        let mut out = String::with_capacity(96 + self.deferred_directory.len() * 64);
        out.push_str(
            "Deferred tools (use `tool_search` -> `tool_describe` -> `tool_call` on demand):",
        );
        for item in &self.deferred_directory {
            out.push_str("\n- ");
            out.push_str(&item.name);
            out.push_str(" [");
            match &item.source {
                ToolSource::Builtin => out.push_str("builtin"),
                ToolSource::Mcp { server_id } => {
                    let _ = write!(out, "mcp:{server_id}");
                }
                ToolSource::MiniApp {
                    bot_username,
                    short_name,
                } => {
                    let _ = write!(out, "miniapp:@{bot_username}/{short_name}");
                }
            }
            out.push_str("]: ");
            out.push_str(&item.short_summary);
        }
        out
    }
}

/// Ranked result returned by [`FabushiToolCatalog::search`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSearchHit {
    pub name: String,
    pub short_summary: String,
    pub source: ToolSource,
    pub tier: ToolExposureTier,
    pub score: f64,
}

/// Complete schema detail returned on demand by [`FabushiToolCatalog::describe`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSchemaDetail {
    pub name: String,
    pub short_summary: String,
    pub description: String,
    pub parameters_schema: Value,
    pub tags: Vec<String>,
    pub source: ToolSource,
    pub concurrency_safe: bool,
}

#[derive(Debug, Clone)]
struct ToolSlot {
    def: ToolDefinition,
    scene_lower: Option<String>,
}

/// Progressive two-tier tool catalog supporting built-in, MCP, & Mini-App tools with inverted-index BM25 discovery.
#[derive(Debug, Clone)]
pub struct FabushiToolCatalog {
    slots: Vec<Option<ToolSlot>>,
    free_ids: Vec<u32>,
    name_to_id: HashMap<String, u32>,
    ordered_names: BTreeMap<String, u32>,
    mcp_by_server: HashMap<String, Vec<u32>>,
    miniapp_by_app: HashMap<(String, String), Vec<u32>>,
    index: Bm25InvertedIndex,
}

impl Default for FabushiToolCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl FabushiToolCatalog {
    /// Creates a new catalog pre-populated with the three core progressive-discovery meta-tools:
    /// `tool_search`, `tool_describe`, and `tool_call`.
    pub fn new() -> Self {
        let mut catalog = Self {
            slots: Vec::new(),
            free_ids: Vec::new(),
            name_to_id: HashMap::new(),
            ordered_names: BTreeMap::new(),
            mcp_by_server: HashMap::new(),
            miniapp_by_app: HashMap::new(),
            index: Bm25InvertedIndex::new(),
        };
        for meta in builtin_meta_tools() {
            catalog.insert_unchecked(meta);
        }
        catalog
    }

    pub fn len(&self) -> usize {
        self.name_to_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.name_to_id.is_empty()
    }

    /// Registers a tool definition and updates the inverted BM25 index.
    pub fn register(&mut self, mut def: ToolDefinition) -> Result<(), CatalogError> {
        let name = def.name.trim().to_string();
        if name.is_empty() {
            return Err(CatalogError::EmptyName);
        }
        if is_meta_tool_name(&name) {
            return Err(CatalogError::ReservedMetaTool { name });
        }
        if self.name_to_id.contains_key(&name) {
            return Err(CatalogError::DuplicateTool { name });
        }
        def.name = name;
        self.insert_unchecked(def);
        Ok(())
    }

    /// Registers an external MCP tool, defaulting to [`ToolExposureTier::Deferred`]
    /// so external MCP servers never flood the main prompt with full JSON schemas.
    pub fn register_mcp_tool(
        &mut self,
        server_id: impl Into<String>,
        name: impl Into<String>,
        short_summary: impl Into<String>,
        description: impl Into<String>,
        parameters_schema: Value,
        tags: Vec<String>,
        concurrency_safe: bool,
    ) -> Result<(), CatalogError> {
        self.register(ToolDefinition {
            name: name.into(),
            short_summary: short_summary.into(),
            description: description.into(),
            parameters_schema,
            tags,
            tier: ToolExposureTier::Deferred,
            source: ToolSource::Mcp {
                server_id: server_id.into(),
            },
            concurrency_safe,
        })
    }

    /// Registers a projected Mini-App tool under `ToolExposureTier::DirectScene { scene: "miniapp" }`.
    #[allow(clippy::too_many_arguments)]
    pub fn register_miniapp_tool(
        &mut self,
        bot_username: impl Into<String>,
        short_name: impl Into<String>,
        name: impl Into<String>,
        short_summary: impl Into<String>,
        description: impl Into<String>,
        parameters_schema: Value,
        tags: Vec<String>,
        concurrency_safe: bool,
    ) -> Result<(), CatalogError> {
        self.register(ToolDefinition {
            name: name.into(),
            short_summary: short_summary.into(),
            description: description.into(),
            parameters_schema,
            tags,
            tier: ToolExposureTier::DirectScene {
                scene: MINIAPP_SCENE_NAME.to_string(),
            },
            source: ToolSource::MiniApp {
                bot_username: bot_username.into(),
                short_name: short_name.into(),
            },
            concurrency_safe,
        })
    }

    /// Batch-registers projected Mini-App tools into `ToolExposureTier::DirectScene { scene: "miniapp" }`.
    /// Returns the number of tools newly registered (duplicates are skipped).
    pub fn register_projected_miniapp_tools(
        &mut self,
        projected: &[crate::miniapp::ProjectedMiniAppTool],
    ) -> usize {
        let mut count = 0usize;
        for tool in projected {
            if self.register(tool.to_catalog_definition()).is_ok() {
                count += 1;
            }
        }
        count
    }

    /// Removes a non-meta tool by name and updates the inverted BM25 index.
    pub fn unregister(&mut self, name: &str) -> bool {
        if is_meta_tool_name(name) {
            return false;
        }
        let Some(doc_id) = self.name_to_id.remove(name) else {
            return false;
        };
        self.ordered_names.remove(name);
        if let Some(slot) = self.slots[doc_id as usize].take() {
            match &slot.def.source {
                ToolSource::Mcp { server_id } => {
                    if let Some(ids) = self.mcp_by_server.get_mut(server_id) {
                        if let Some(pos) = ids.iter().position(|&id| id == doc_id) {
                            ids.swap_remove(pos);
                        }
                        if ids.is_empty() {
                            self.mcp_by_server.remove(server_id);
                        }
                    }
                }
                ToolSource::MiniApp {
                    bot_username,
                    short_name,
                } => {
                    let key = (
                        bot_username.trim().trim_start_matches('@').to_string(),
                        short_name.trim().to_string(),
                    );
                    if let Some(ids) = self.miniapp_by_app.get_mut(&key) {
                        if let Some(pos) = ids.iter().position(|&id| id == doc_id) {
                            ids.swap_remove(pos);
                        }
                        if ids.is_empty() {
                            self.miniapp_by_app.remove(&key);
                        }
                    }
                }
                ToolSource::Builtin => {}
            }
        }
        self.index.remove_doc(doc_id);
        self.free_ids.push(doc_id);
        true
    }

    /// Unregisters all MCP tools belonging to `server_id` in `O(K)` via secondary server index.
    pub fn unregister_mcp_server(&mut self, server_id: &str) -> usize {
        let Some(doc_ids) = self.mcp_by_server.remove(server_id) else {
            return 0;
        };
        self.remove_doc_ids_batch(&doc_ids)
    }

    /// Unregisters all projected tools belonging to `(bot_username, short_name)` in `O(K)`.
    pub fn unregister_miniapp(&mut self, bot_username: &str, short_name: &str) -> usize {
        let key = (
            bot_username.trim().trim_start_matches('@').to_string(),
            short_name.trim().to_string(),
        );
        let Some(doc_ids) = self.miniapp_by_app.remove(&key) else {
            return 0;
        };
        self.remove_doc_ids_batch(&doc_ids)
    }

    fn remove_doc_ids_batch(&mut self, doc_ids: &[u32]) -> usize {
        let mut removed_count = 0usize;
        for &doc_id in doc_ids {
            if let Some(slot) = self.slots[doc_id as usize].take() {
                self.name_to_id.remove(&slot.def.name);
                self.ordered_names.remove(&slot.def.name);
                self.free_ids.push(doc_id);
                removed_count += 1;
            }
        }
        self.index.remove_docs_batch(doc_ids);
        removed_count
    }

    /// Builds the two-tier LLM turn payload:
    /// - Full schemas only for `DirectCore`, matching `active_scenes`, and `hydrated_tools`.
    /// - Compact summaries (without JSON schema) for all remaining `Deferred` / inactive-scene tools.
    pub fn build_prompt_payload(
        &self,
        active_scenes: &[&str],
        hydrated_tools: &HashSet<String>,
    ) -> ToolPromptPayload {
        let scene_set: HashSet<String> = active_scenes
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let mut direct_schemas = Vec::new();
        let mut deferred_directory = Vec::with_capacity(self.name_to_id.len());

        for &doc_id in self.ordered_names.values() {
            let Some(slot) = self.slots[doc_id as usize].as_ref() else {
                continue;
            };
            let def = &slot.def;
            let is_direct = match &def.tier {
                ToolExposureTier::DirectCore => true,
                ToolExposureTier::DirectScene { .. } => slot
                    .scene_lower
                    .as_deref()
                    .is_some_and(|s| scene_set.contains(s)),
                ToolExposureTier::Deferred => false,
            } || hydrated_tools.contains(&def.name);

            if is_direct {
                direct_schemas.push(DirectToolSchema {
                    name: def.name.clone(),
                    description: def.description.clone(),
                    parameters_schema: def.parameters_schema.clone(),
                    source: def.source.clone(),
                    concurrency_safe: def.concurrency_safe,
                });
            } else {
                deferred_directory.push(DeferredToolSummary {
                    name: def.name.clone(),
                    short_summary: def.short_summary.clone(),
                    source: def.source.clone(),
                    tags: def.tags.clone(),
                });
            }
        }

        let injected_schema_count = direct_schemas.len();
        let deferred_count = deferred_directory.len();

        ToolPromptPayload {
            direct_schemas,
            deferred_directory,
            total_registered: self.name_to_id.len(),
            injected_schema_count,
            deferred_count,
        }
    }

    /// Searches tools using inverted-index Okapi BM25 over weighted tool name, tags, summary, and description.
    pub fn search(&self, query: &str, limit: usize) -> Vec<ToolSearchHit> {
        let winners = self.index.search_top_k(query, limit, |doc_id| {
            self.slots[doc_id as usize]
                .as_ref()
                .map_or("", |s| s.def.name.as_str())
        });
        let mut out = Vec::with_capacity(winners.len());
        for (doc_id, score) in winners {
            if let Some(slot) = self.slots[doc_id as usize].as_ref() {
                out.push(ToolSearchHit {
                    name: slot.def.name.clone(),
                    short_summary: slot.def.short_summary.clone(),
                    source: slot.def.source.clone(),
                    tier: slot.def.tier.clone(),
                    score,
                });
            }
        }
        out
    }

    /// Retrieves full JSON schema details on demand in `O(1)` (backing the `tool_describe` meta-tool).
    pub fn describe(&self, name: &str) -> Option<ToolSchemaDetail> {
        let &doc_id = self.name_to_id.get(name.trim())?;
        let def = &self.slots[doc_id as usize].as_ref()?.def;
        Some(ToolSchemaDetail {
            name: def.name.clone(),
            short_summary: def.short_summary.clone(),
            description: def.description.clone(),
            parameters_schema: def.parameters_schema.clone(),
            tags: def.tags.clone(),
            source: def.source.clone(),
            concurrency_safe: def.concurrency_safe,
        })
    }

    /// Resolves any registered tool definition by exact name in `O(1)` (backing `tool_call` dispatch).
    pub fn resolve_call_target(&self, name: &str) -> Option<&ToolDefinition> {
        let &doc_id = self.name_to_id.get(name.trim())?;
        self.slots[doc_id as usize].as_ref().map(|s| &s.def)
    }

    fn insert_unchecked(&mut self, def: ToolDefinition) {
        let doc_id = if let Some(id) = self.free_ids.pop() {
            id
        } else {
            let id = self.slots.len() as u32;
            self.slots.push(None);
            id
        };

        let is_meta = is_meta_tool_name(&def.name);
        let scene_lower = match &def.tier {
            ToolExposureTier::DirectScene { scene } => Some(scene.trim().to_ascii_lowercase()),
            _ => None,
        };

        let mut fields: Vec<(&str, u32)> = Vec::with_capacity(4 + def.tags.len());
        fields.push((&def.name, 3));
        for tag in &def.tags {
            fields.push((tag.as_str(), 2));
        }
        fields.push((&def.short_summary, 2));
        fields.push((&def.description, 1));
        match &def.source {
            ToolSource::Mcp { server_id } => fields.push((server_id.as_str(), 2)),
            ToolSource::MiniApp {
                bot_username,
                short_name,
            } => {
                fields.push((bot_username.as_str(), 2));
                fields.push((short_name.as_str(), 2));
            }
            ToolSource::Builtin => {}
        }
        self.index.insert_doc(doc_id, is_meta, fields);

        match &def.source {
            ToolSource::Mcp { server_id } => {
                self.mcp_by_server
                    .entry(server_id.clone())
                    .or_default()
                    .push(doc_id);
            }
            ToolSource::MiniApp {
                bot_username,
                short_name,
            } => {
                self.miniapp_by_app
                    .entry((
                        bot_username.trim().trim_start_matches('@').to_string(),
                        short_name.trim().to_string(),
                    ))
                    .or_default()
                    .push(doc_id);
            }
            ToolSource::Builtin => {}
        }
        self.name_to_id.insert(def.name.clone(), doc_id);
        self.ordered_names.insert(def.name.clone(), doc_id);
        self.slots[doc_id as usize] = Some(ToolSlot { def, scene_lower });
    }
}

fn is_meta_tool_name(name: &str) -> bool {
    matches!(name, META_TOOL_SEARCH | META_TOOL_DESCRIBE | META_TOOL_CALL)
}

fn builtin_meta_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: META_TOOL_SEARCH.to_string(),
            short_summary: "Search deferred built-in and MCP tools using BM25 keywords".to_string(),
            description: "Search the deferred tool catalog by capability keywords and return ranked candidate tool names and short summaries.".to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Natural language or identifier search query" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 8 }
                },
                "required": ["query"]
            }),
            tags: vec!["meta".into(), "discovery".into()],
            tier: ToolExposureTier::DirectCore,
            source: ToolSource::Builtin,
            concurrency_safe: true,
        },
        ToolDefinition {
            name: META_TOOL_DESCRIBE.to_string(),
            short_summary: "Retrieve the full JSON parameter schema for a deferred tool".to_string(),
            description: "Fetch the complete description and JSON Schema for a specific tool name before invoking it via tool_call.".to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Exact tool name returned by tool_search" }
                },
                "required": ["name"]
            }),
            tags: vec!["meta".into(), "schema".into()],
            tier: ToolExposureTier::DirectCore,
            source: ToolSource::Builtin,
            concurrency_safe: true,
        },
        ToolDefinition {
            name: META_TOOL_CALL.to_string(),
            short_summary: "Invoke any registered deferred or MCP tool with JSON arguments".to_string(),
            description: "Execute a discovered tool by exact name with validated JSON arguments.".to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Exact tool name to invoke" },
                    "arguments": { "type": "object", "description": "Arguments matching tool_describe schema" }
                },
                "required": ["name", "arguments"]
            }),
            tags: vec!["meta".into(), "dispatch".into()],
            tier: ToolExposureTier::DirectCore,
            source: ToolSource::Builtin,
            concurrency_safe: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_def(
        name: &str,
        summary: &str,
        tier: ToolExposureTier,
        tags: &[&str],
    ) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            short_summary: summary.to_string(),
            description: format!("Detailed documentation for {name}: {summary}"),
            parameters_schema: json!({
                "type": "object",
                "properties": { "input": { "type": "string" } },
                "required": ["input"]
            }),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            tier,
            source: ToolSource::Builtin,
            concurrency_safe: true,
        }
    }

    #[test]
    fn progressive_catalog_prevents_full_schema_bloat_and_supports_scene_and_hydration() {
        let mut catalog = FabushiToolCatalog::new();

        // Register 16 core tools.
        for i in 0..16 {
            catalog
                .register(sample_def(
                    &format!("core_tool_{i}"),
                    "Core workspace tool",
                    ToolExposureTier::DirectCore,
                    &["core"],
                ))
                .expect("register core");
        }

        // Register 3 browser scene tools.
        for name in ["browser_navigate", "browser_snapshot", "browser_click"] {
            catalog
                .register(sample_def(
                    name,
                    "Interactive browser automation action",
                    ToolExposureTier::DirectScene {
                        scene: "browser".into(),
                    },
                    &["browser", "web"],
                ))
                .expect("register scene");
        }

        // Register 120 deferred built-in tools + 10 external MCP tools.
        for i in 0..120 {
            catalog
                .register(sample_def(
                    &format!("deferred_builtin_{i}"),
                    "Specialized long-tail utility",
                    ToolExposureTier::Deferred,
                    &["misc"],
                ))
                .expect("register deferred");
        }
        for i in 0..10 {
            catalog
                .register_mcp_tool(
                    "github",
                    format!("github_issue_{i}"),
                    "Manage GitHub pull requests and issues",
                    "Create, comment on, or close GitHub issues in a repository",
                    json!({"type": "object", "properties": {"repo": {"type": "string"}}}),
                    vec!["github".into(), "issue".into()],
                    false,
                )
                .expect("register mcp");
        }

        // Without browser scene or hydration: only 3 meta + 16 core = 19 schemas injected!
        let payload = catalog.build_prompt_payload(&[], &HashSet::new());
        assert_eq!(payload.total_registered, 152);
        assert_eq!(payload.injected_schema_count, 19);
        assert_eq!(payload.deferred_count, 133);

        // Activating "browser" scene promotes the 3 browser tools without hydrating the other 130.
        let browser_payload = catalog.build_prompt_payload(&["browser"], &HashSet::new());
        assert_eq!(browser_payload.injected_schema_count, 22);
        assert_eq!(browser_payload.deferred_count, 130);

        // Hydrating a discovered MCP tool promotes only that tool into direct schemas.
        let hydrated: HashSet<String> = ["github_issue_3".to_string()].into_iter().collect();
        let hydrated_payload = catalog.build_prompt_payload(&["browser"], &hydrated);
        assert_eq!(hydrated_payload.injected_schema_count, 23);
        assert!(
            hydrated_payload
                .direct_schemas
                .iter()
                .any(|s| s.name == "github_issue_3")
        );
        assert!(
            !hydrated_payload
                .deferred_directory
                .iter()
                .any(|d| d.name == "github_issue_3")
        );

        let prompt = hydrated_payload.render_deferred_directory_prompt();
        assert!(prompt.contains("github_issue_0 [mcp:github]"));
    }

    #[test]
    fn bm25_search_and_describe_retrieve_english_and_cjk_tools() {
        let mut catalog = FabushiToolCatalog::new();
        catalog
            .register_mcp_tool(
                "jira",
                "jira_create_ticket",
                "创建或更新 Jira 缺陷工单",
                "Create or update Jira bug tickets and assign sprint owners",
                json!({"type": "object", "properties": {"project": {"type": "string"}}}),
                vec!["jira".into(), "issue".into(), "工单".into()],
                false,
            )
            .expect("register jira");
        catalog
            .register(sample_def(
                "calendar_schedule_meeting",
                "安排日历会议并发送邀请",
                ToolExposureTier::Deferred,
                &["calendar", "会议"],
            ))
            .expect("register calendar");

        let en_hits = catalog.search("create jira bug ticket", 5);
        assert_eq!(
            en_hits.first().map(|h| h.name.as_str()),
            Some("jira_create_ticket")
        );

        let zh_hits = catalog.search("安排会议", 5);
        assert_eq!(
            zh_hits.first().map(|h| h.name.as_str()),
            Some("calendar_schedule_meeting")
        );

        let schema = catalog
            .describe("jira_create_ticket")
            .expect("describe jira");
        assert_eq!(
            schema.parameters_schema["properties"]["project"]["type"],
            "string"
        );
        assert!(catalog.resolve_call_target("jira_create_ticket").is_some());

        // Unregistering MCP server cleans both catalog and BM25 index.
        assert_eq!(catalog.unregister_mcp_server("jira"), 1);
        assert!(catalog.describe("jira_create_ticket").is_none());
        assert!(catalog.search("jira ticket", 5).is_empty());
    }
}
