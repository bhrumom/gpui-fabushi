//! First-class AI Bot (`app.fabushi.bot.declaration`) & Creations (`app.fabushi.creation.item`) Lexicons.

use serde::{Deserialize, Serialize};

use crate::error::{AtprotoError, Result};
use crate::lexicon::{Validate, validate_blob, validate_opt_text, validate_req_text, validate_uri_str};
use crate::repo::BlobRef;
use crate::richtext::{TAG_MAX_BYTES, TAG_MAX_GRAPHEMES, validate_text_limits};
use crate::syntax::{Datetime, Did};

/// Canonical NSID for the AI Bot sidecar declaration record (`rkey: "self"`).
pub const BOT_DECLARATION_COLLECTION: &str = "app.fabushi.bot.declaration";

/// Canonical literal record key for `app.fabushi.bot.declaration`.
pub const BOT_DECLARATION_RKEY: &str = "self";

/// Canonical NSID for user/bot creations (`rkey: "tid"`).
pub const CREATION_ITEM_COLLECTION: &str = "app.fabushi.creation.item";

/// Default anti-loop maximum consecutive bot hops per thread (`5`).
pub const DEFAULT_BOT_MAX_LOOP_HOPS: u32 = 5;

/// Default per-(bot, thread) reply cooldown in milliseconds (`30,000` ms).
pub const DEFAULT_BOT_COOLDOWN_MS: u64 = 30_000;

/// Maximum UTF-8 byte length of a bot persona prompt (`3,000` bytes).
pub const MAX_BOT_PERSONA_BYTES: usize = 3_000;

fn default_bot_declaration_type() -> String {
    BOT_DECLARATION_COLLECTION.to_owned()
}

fn default_creation_item_type() -> String {
    CREATION_ITEM_COLLECTION.to_owned()
}

fn default_max_loop_hops() -> u32 {
    DEFAULT_BOT_MAX_LOOP_HOPS
}

fn default_cooldown_ms() -> u64 {
    DEFAULT_BOT_COOLDOWN_MS
}

/// First-class AI actor classification (`bot` | `hybrid_agent`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotActorKind {
    Bot,
    HybridAgent,
}

/// Execution autonomy mode for an ATProto AI Bot (`manual` | `mention_only` | `reactive` | `autonomous`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAutonomyMode {
    Manual,
    MentionOnly,
    Reactive,
    Autonomous,
}

/// Sidecar declaration record stored in an AI Bot's PDS repo (`$type: "app.fabushi.bot.declaration"`, `rkey: "self"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotDeclaration {
    #[serde(rename = "$type", default = "default_bot_declaration_type")]
    pub record_type: String,
    pub actor_kind: BotActorKind,
    pub owner_did: Did,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_model: Option<String>,
    pub autonomy_mode: BotAutonomyMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona: Option<String>,
    #[serde(default = "default_max_loop_hops")]
    pub max_loop_hops: u32,
    #[serde(default = "default_cooldown_ms")]
    pub cooldown_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub creation_endpoints: Vec<String>,
    pub created_at: Datetime,
}

impl BotDeclaration {
    pub const COLLECTION: &'static str = BOT_DECLARATION_COLLECTION;
    pub const RKEY: &'static str = BOT_DECLARATION_RKEY;

    /// Constructs a `BotDeclaration` populated with canonical `$type` and loop-guard defaults.
    pub fn new(
        actor_kind: BotActorKind,
        owner_did: Did,
        autonomy_mode: BotAutonomyMode,
        created_at: Datetime,
    ) -> Self {
        Self {
            record_type: default_bot_declaration_type(),
            actor_kind,
            owner_did,
            bot_badge: None,
            bot_model: None,
            autonomy_mode,
            capabilities: Vec::new(),
            persona: None,
            max_loop_hops: DEFAULT_BOT_MAX_LOOP_HOPS,
            cooldown_ms: DEFAULT_BOT_COOLDOWN_MS,
            creation_endpoints: Vec::new(),
            created_at,
        }
    }

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = BOT_DECLARATION_COLLECTION;
        if self.record_type != BOT_DECLARATION_COLLECTION {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "$type must equal '{BOT_DECLARATION_COLLECTION}', got '{}'",
                    self.record_type
                ),
            ));
        }
        validate_opt_text(SCHEMA, "botBadge", self.bot_badge.as_deref(), 64, 32)?;
        validate_opt_text(SCHEMA, "botModel", self.bot_model.as_deref(), 128, 128)?;
        if let Some(persona) = &self.persona
            && persona.len() > MAX_BOT_PERSONA_BYTES
        {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "persona byte length {} exceeds max {MAX_BOT_PERSONA_BYTES} bytes",
                    persona.len()
                ),
            ));
        }
        if self.capabilities.len() > 32 {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("capabilities count {} exceeds max 32", self.capabilities.len()),
            ));
        }
        for cap in &self.capabilities {
            if cap.is_empty() || cap.len() > 64 {
                return Err(AtprotoError::lexicon(
                    SCHEMA,
                    "each capability must be 1..=64 bytes",
                ));
            }
        }
        if !(1..=20).contains(&self.max_loop_hops) {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("maxLoopHops {} must be in 1..=20", self.max_loop_hops),
            ));
        }
        if self.creation_endpoints.len() > 16 {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "creationEndpoints count {} exceeds max 16",
                    self.creation_endpoints.len()
                ),
            ));
        }
        for endpoint in &self.creation_endpoints {
            validate_uri_str(SCHEMA, "creationEndpoints[]", endpoint, 2_048)?;
        }
        Ok(())
    }
}

impl Validate for BotDeclaration {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}

/// Apple vertical creation category (`book` | `music` | `game` | `app`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreationKind {
    Book,
    Music,
    Game,
    App,
}

/// Moderation / publishing lifecycle state of a creation (`draft` | `pending_review` | `approved` | `rejected`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreationReviewStatus {
    Draft,
    PendingReview,
    Approved,
    Rejected,
}

fn default_creation_review_status() -> CreationReviewStatus {
    CreationReviewStatus::Draft
}

/// Creation item record stored in a Human or AI Bot's PDS repo (`$type: "app.fabushi.creation.item"`, `rkey: "tid"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreationItem {
    #[serde(rename = "$type", default = "default_creation_item_type")]
    pub record_type: String,
    pub kind: CreationKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_did: Option<Did>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_did: Option<Did>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_did: Option<Did>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(default = "default_creation_review_status")]
    pub review_status: CreationReviewStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    pub created_at: Datetime,
}

impl CreationItem {
    pub const COLLECTION: &'static str = CREATION_ITEM_COLLECTION;

    /// Constructs a new `CreationItem` with canonical `$type`.
    pub fn new(
        kind: CreationKind,
        title: impl Into<String>,
        author_did: Did,
        review_status: CreationReviewStatus,
        created_at: Datetime,
    ) -> Self {
        Self {
            record_type: default_creation_item_type(),
            kind,
            title: title.into(),
            summary: None,
            author_did: Some(author_did),
            owner_did: None,
            bot_did: None,
            cover_blob: None,
            artifact_blob: None,
            external_url: None,
            review_status,
            tags: Vec::new(),
            metadata: None,
            created_at,
        }
    }

    pub fn validate(&self) -> Result<()> {
        const SCHEMA: &str = CREATION_ITEM_COLLECTION;
        if self.record_type != CREATION_ITEM_COLLECTION {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!(
                    "$type must equal '{CREATION_ITEM_COLLECTION}', got '{}'",
                    self.record_type
                ),
            ));
        }
        validate_req_text(SCHEMA, "title", &self.title, 200, 100)?;
        validate_opt_text(SCHEMA, "summary", self.summary.as_deref(), 3_000, 500)?;
        if let Some(cover) = &self.cover_blob {
            validate_blob(SCHEMA, "coverBlob", cover, 2_000_000, &["image/*"])?;
        }
        if let Some(artifact) = &self.artifact_blob {
            validate_blob(SCHEMA, "artifactBlob", artifact, 300_000_000, &[])?;
        }
        if let Some(url) = &self.external_url {
            validate_uri_str(SCHEMA, "externalUrl", url, 2_048)?;
        }
        if self.tags.len() > 16 {
            return Err(AtprotoError::lexicon(
                SCHEMA,
                format!("tags count {} exceeds max 16", self.tags.len()),
            ));
        }
        for tag in &self.tags {
            if tag.is_empty() {
                return Err(AtprotoError::lexicon(SCHEMA, "tag must not be empty"));
            }
            validate_text_limits(tag, TAG_MAX_BYTES, TAG_MAX_GRAPHEMES)
                .map_err(|e| AtprotoError::lexicon(SCHEMA, format!("tags: {e}")))?;
        }
        Ok(())
    }
}

impl Validate for CreationItem {
    fn validate(&self) -> Result<()> {
        Self::validate(self)
    }
}
