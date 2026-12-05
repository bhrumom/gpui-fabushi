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

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

pub const META_TOOL_SEARCH: &str = "tool_search";
pub const META_TOOL_DESCRIBE: &str = "tool_describe";
pub const META_TOOL_CALL: &str = "tool_call";

const BM25_K1: f64 = 1.5;
const BM25_B: f64 = 0.75;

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
    Mcp { server_id: String },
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
        let mut lines = Vec::with_capacity(self.deferred_directory.len() + 2);
        lines.push(
            "Deferred tools (use `tool_search` -> `tool_describe` -> `tool_call` on demand):"
                .to_string(),
        );
        for item in &self.deferred_directory {
            let source_tag = match &item.source {
                ToolSource::Builtin => "builtin".to_string(),
                ToolSource::Mcp { server_id } => format!("mcp:{server_id}"),
            };
            lines.push(format!(
                "- {} [{}]: {}",
                item.name, source_tag, item.short_summary
            ));
        }
        lines.join("\n")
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
struct IndexedDoc {
    term_freqs: HashMap<String, usize>,
    length: usize,
}

/// Progressive two-tier tool catalog supporting built-in & MCP tools with BM25 discovery.
#[derive(Debug, Clone)]
pub struct FabushiToolCatalog {
    tools: BTreeMap<String, ToolDefinition>,
    index: HashMap<String, IndexedDoc>,
    doc_freqs: HashMap<String, usize>,
    total_doc_len: usize,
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
            tools: BTreeMap::new(),
            index: HashMap::new(),
            doc_freqs: HashMap::new(),
            total_doc_len: 0,
        };
        for meta in builtin_meta_tools() {
            catalog.insert_unchecked(meta);
        }
        catalog
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Registers a tool definition and updates the BM25 index.
    pub fn register(&mut self, mut def: ToolDefinition) -> Result<(), CatalogError> {
        let name = def.name.trim().to_string();
        if name.is_empty() {
            return Err(CatalogError::EmptyName);
        }
        if is_meta_tool_name(&name) {
            return Err(CatalogError::ReservedMetaTool { name });
        }
        if self.tools.contains_key(&name) {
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

    /// Removes a non-meta tool by name and updates the BM25 index.
    pub fn unregister(&mut self, name: &str) -> bool {
        if is_meta_tool_name(name) {
            return false;
        }
        if self.tools.remove(name).is_some() {
            self.remove_from_index(name);
            true
        } else {
            false
        }
    }

    /// Unregisters all MCP tools belonging to `server_id`, returning how many were removed.
    pub fn unregister_mcp_server(&mut self, server_id: &str) -> usize {
        let to_remove: Vec<String> = self
            .tools
            .iter()
            .filter_map(|(name, def)| match &def.source {
                ToolSource::Mcp { server_id: sid } if sid == server_id => Some(name.clone()),
                _ => None,
            })
            .collect();
        for name in &to_remove {
            self.tools.remove(name);
            self.remove_from_index(name);
        }
        to_remove.len()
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
        let mut deferred_directory = Vec::new();

        for def in self.tools.values() {
            let is_direct = match &def.tier {
                ToolExposureTier::DirectCore => true,
                ToolExposureTier::DirectScene { scene } => {
                    scene_set.contains(&scene.trim().to_ascii_lowercase())
                }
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
            total_registered: self.tools.len(),
            injected_schema_count,
            deferred_count,
        }
    }

    /// Searches tools using Okapi BM25 over weighted tool name, tags, summary, and description.
    pub fn search(&self, query: &str, limit: usize) -> Vec<ToolSearchHit> {
        if limit == 0 {
            return Vec::new();
        }
        let query_terms: Vec<String> = tokenize(query)
            .into_iter()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if query_terms.is_empty() || self.index.is_empty() {
            return Vec::new();
        }

        let n_docs = self.index.len() as f64;
        let avg_dl = (self.total_doc_len as f64 / n_docs).max(1.0);

        let mut scored: Vec<ToolSearchHit> = Vec::new();
        for (name, doc) in &self.index {
            if is_meta_tool_name(name) {
                continue;
            }
            let mut score = 0.0f64;
            let dl = doc.length as f64;
            for term in &query_terms {
                let Some(&tf_raw) = doc.term_freqs.get(term) else {
                    continue;
                };
                let tf = tf_raw as f64;
                let df = *self.doc_freqs.get(term).unwrap_or(&0) as f64;
                let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
                let denom = tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (dl / avg_dl));
                score += idf * ((tf * (BM25_K1 + 1.0)) / denom);
            }
            if score > 0.0 {
                if let Some(def) = self.tools.get(name) {
                    scored.push(ToolSearchHit {
                        name: def.name.clone(),
                        short_summary: def.short_summary.clone(),
                        source: def.source.clone(),
                        tier: def.tier.clone(),
                        score,
                    });
                }
            }
        }

        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.name.cmp(&b.name))
        });
        scored.truncate(limit);
        scored
    }

    /// Retrieves full JSON schema details on demand (backing the `tool_describe` meta-tool).
    pub fn describe(&self, name: &str) -> Option<ToolSchemaDetail> {
        let def = self.tools.get(name.trim())?;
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

    /// Resolves any registered tool definition by exact name (backing `tool_call` dispatch).
    pub fn resolve_call_target(&self, name: &str) -> Option<&ToolDefinition> {
        self.tools.get(name.trim())
    }

    fn insert_unchecked(&mut self, def: ToolDefinition) {
        let doc = index_tool_definition(&def);
        self.total_doc_len += doc.length;
        for term in doc.term_freqs.keys() {
            *self.doc_freqs.entry(term.clone()).or_insert(0) += 1;
        }
        self.index.insert(def.name.clone(), doc);
        self.tools.insert(def.name.clone(), def);
    }

    fn remove_from_index(&mut self, name: &str) {
        if let Some(doc) = self.index.remove(name) {
            self.total_doc_len = self.total_doc_len.saturating_sub(doc.length);
            for term in doc.term_freqs.keys() {
                if let Some(df) = self.doc_freqs.get_mut(term) {
                    if *df <= 1 {
                        self.doc_freqs.remove(term);
                    } else {
                        *df -= 1;
                    }
                }
            }
        }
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

fn index_tool_definition(def: &ToolDefinition) -> IndexedDoc {
    let mut term_freqs: HashMap<String, usize> = HashMap::new();
    let mut total_len = 0usize;

    let mut add_weighted = |text: &str, weight: usize| {
        for tok in tokenize(text) {
            *term_freqs.entry(tok).or_insert(0) += weight;
            total_len += weight;
        }
    };

    add_weighted(&def.name, 3);
    for tag in &def.tags {
        add_weighted(tag, 2);
    }
    add_weighted(&def.short_summary, 2);
    add_weighted(&def.description, 1);

    if let ToolSource::Mcp { server_id } = &def.source {
        add_weighted(server_id, 2);
    }

    IndexedDoc {
        term_freqs,
        length: total_len,
    }
}

/// Tokenizes ASCII identifiers (splitting `snake_case`, `kebab-case`, `camelCase`) and CJK unigrams/bigrams.
fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        let whole = buf.to_ascii_lowercase();
        out.push(whole);
        // Split camelCase segments into sub-tokens.
        let mut part = String::new();
        let chars: Vec<char> = buf.chars().collect();
        for (i, &ch) in chars.iter().enumerate() {
            if i > 0
                && ch.is_ascii_uppercase()
                && chars[i - 1].is_ascii_lowercase()
                && !part.is_empty()
            {
                out.push(part.to_ascii_lowercase());
                part.clear();
            }
            part.push(ch);
        }
        if !part.is_empty() && part.len() < buf.len() {
            out.push(part.to_ascii_lowercase());
        }
        buf.clear();
    };

    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        for &c in run.iter() {
            out.push(c.to_string());
        }
        for pair in run.windows(2) {
            let mut bigram = String::with_capacity(8);
            bigram.push(pair[0]);
            bigram.push(pair[1]);
            out.push(bigram);
        }
        run.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut tokens);
            ascii_buf.push(ch);
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii_buf, &mut tokens);
            cjk_run.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut tokens);
            flush_cjk(&mut cjk_run, &mut tokens);
        }
    }
    flush_ascii(&mut ascii_buf, &mut tokens);
    flush_cjk(&mut cjk_run, &mut tokens);

    tokens
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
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
