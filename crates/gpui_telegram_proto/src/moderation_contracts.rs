//! Canonical Wire Contracts for Fabushi Full AI Moderation, Visibility Controls,
//! Official Designated Model Policies, and Reporter-Quota Community Reporting
//! (`/api/v1/fabushi/moderation/*`).
//!
//! Covers all 10 publishable public content domains with zero human-review bottlenecks:
//! Music, MiniApp, Game, Book, Product, Moment, CommunityPost, CodeScene,
//! MarketplaceApp, and AutomationApp.

use std::fmt;

use serde::{Deserialize, Serialize};

/// System bot user ID for the Official Fabushi AI Reviewer (`@FabushiReviewBot`).
pub const FABUSHI_MODERATION_BOT_USER_ID: i64 = 777_030;
/// Canonical handle (without leading `@`) for the Official Fabushi AI Reviewer bot.
pub const FABUSHI_MODERATION_BOT_USERNAME: &str = "FabushiReviewBot";
/// Canonical display name for the Official Fabushi AI Reviewer bot.
pub const FABUSHI_MODERATION_BOT_DISPLAY_NAME: &str = "Fabushi AI 审核员";
/// Canonical rubric version enforced across all 10 specialized AI reviewers.
pub const MODERATION_RUBRIC_VERSION_V1: &str = "fabushi.moderation.v1";

/// All 10 publishable public content domains governed by Fabushi's specialized AI reviewers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModerationContentDomain {
    Music,
    MiniApp,
    Game,
    Book,
    Product,
    Moment,
    CommunityPost,
    CodeScene,
    MarketplaceApp,
    AutomationApp,
}

impl ModerationContentDomain {
    /// Complete ordered list of all 10 publishable domains.
    pub const ALL: [Self; 10] = [
        Self::Music,
        Self::MiniApp,
        Self::Game,
        Self::Book,
        Self::Product,
        Self::Moment,
        Self::CommunityPost,
        Self::CodeScene,
        Self::MarketplaceApp,
        Self::AutomationApp,
    ];

    /// Canonical `snake_case` wire identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Music => "music",
            Self::MiniApp => "mini_app",
            Self::Game => "game",
            Self::Book => "book",
            Self::Product => "product",
            Self::Moment => "moment",
            Self::CommunityPost => "community_post",
            Self::CodeScene => "code_scene",
            Self::MarketplaceApp => "marketplace_app",
            Self::AutomationApp => "automation_app",
        }
    }

    /// Parses canonical `snake_case` and common aliases into a [`ModerationContentDomain`].
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized: String = raw
            .trim()
            .chars()
            .map(|c| {
                if c == '-' || c == ' ' {
                    '_'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        match normalized.as_str() {
            "music" | "song" | "audio" | "album" => Some(Self::Music),
            "mini_app" | "miniapp" | "app" | "webapp" | "web_app" | "fapp" => Some(Self::MiniApp),
            "game" | "games" => Some(Self::Game),
            "book" | "books" | "ebook" => Some(Self::Book),
            "product" | "products" | "goods" | "shop_goods" | "shop" => Some(Self::Product),
            "moment" | "moments" | "feed" => Some(Self::Moment),
            "community_post" | "communitypost" | "post" | "tweet" | "community" => {
                Some(Self::CommunityPost)
            }
            "code_scene" | "codescene" | "scene" | "scenes" => Some(Self::CodeScene),
            "marketplace_app" | "marketplaceapp" | "marketplace" | "mcp" | "plugin"
            | "connector" => Some(Self::MarketplaceApp),
            "automation_app" | "automationapp" | "automation" | "script_app" | "workflow_app" => {
                Some(Self::AutomationApp)
            }
            _ => None,
        }
    }

    /// Concise Chinese display label for UI badges and `@FabushiReviewBot` notifications.
    pub const fn display_name_zh(self) -> &'static str {
        match self {
            Self::Music => "音乐",
            Self::MiniApp => "小程序",
            Self::Game => "游戏",
            Self::Book => "图书",
            Self::Product => "商品",
            Self::Moment => "动态",
            Self::CommunityPost => "推文/社区帖",
            Self::CodeScene => "代码场景",
            Self::MarketplaceApp => "插件市场应用",
            Self::AutomationApp => "自动化脚本",
        }
    }

    /// Concise English display label for UI badges and `@FabushiReviewBot` notifications.
    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::Music => "Music",
            Self::MiniApp => "Mini-App",
            Self::Game => "Game",
            Self::Book => "Book",
            Self::Product => "Product",
            Self::Moment => "Moment",
            Self::CommunityPost => "Community Post",
            Self::CodeScene => "Code Scene",
            Self::MarketplaceApp => "Marketplace App",
            Self::AutomationApp => "Automation App",
        }
    }

    /// Specialized Chinese AI reviewer persona title for this content domain.
    pub const fn reviewer_persona_zh(self) -> &'static str {
        match self {
            Self::Music => "音乐专用 AI 审核员",
            Self::MiniApp => "小程序专用 AI 审核员",
            Self::Game => "游戏专用 AI 审核员",
            Self::Book => "图书专用 AI 审核员",
            Self::Product => "商品专用 AI 审核员",
            Self::Moment => "动态专用 AI 审核员",
            Self::CommunityPost => "推文/社区帖专用 AI 审核员",
            Self::CodeScene => "代码场景专用 AI 审核员",
            Self::MarketplaceApp => "插件与连接器专用 AI 审核员",
            Self::AutomationApp => "自动化脚本专用 AI 审核员",
        }
    }

    /// Specialized English AI reviewer persona title for this content domain.
    pub const fn reviewer_persona_en(self) -> &'static str {
        match self {
            Self::Music => "Fabushi Dedicated Music AI Reviewer",
            Self::MiniApp => "Fabushi Dedicated Mini-App AI Reviewer",
            Self::Game => "Fabushi Dedicated Game AI Reviewer",
            Self::Book => "Fabushi Dedicated Book AI Reviewer",
            Self::Product => "Fabushi Dedicated Product AI Reviewer",
            Self::Moment => "Fabushi Dedicated Moment AI Reviewer",
            Self::CommunityPost => "Fabushi Dedicated Community Post AI Reviewer",
            Self::CodeScene => "Fabushi Dedicated Code Scene AI Reviewer",
            Self::MarketplaceApp => "Fabushi Dedicated Marketplace Plugin AI Reviewer",
            Self::AutomationApp => "Fabushi Dedicated Automation Script AI Reviewer",
        }
    }

    /// Minimum overall score required for public publication under the Fabushi rubric.
    pub const fn min_overall_score(self) -> u8 {
        match self {
            Self::MiniApp
            | Self::Game
            | Self::CodeScene
            | Self::Product
            | Self::MarketplaceApp
            | Self::AutomationApp => 85,
            Self::Music | Self::Book | Self::Moment | Self::CommunityPost => 80,
        }
    }

    /// Minimum safety/compliance dimension score enforced in Rust across all domains.
    pub const fn min_safety_score(self) -> u8 {
        90
    }
}

impl fmt::Display for ModerationContentDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Content audience visibility controlling whether public AI moderation applies.
///
/// Defaults to `Public` for backward compatibility with legacy JSON payloads where `visibility`
/// is omitted, while explicitly allowing `Private` (self-only, never enters public feeds/catalogs,
/// bypasses AI review with zero quota cost).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentVisibility {
    Private,
    #[default]
    Public,
}

impl ContentVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "private" | "self" | "only_me" | "私密" | "仅自己可见" => Some(Self::Private),
            "public" | "everyone" | "公开" => Some(Self::Public),
            _ => None,
        }
    }

    pub const fn is_private(self) -> bool {
        matches!(self, Self::Private)
    }

    pub const fn is_public(self) -> bool {
        matches!(self, Self::Public)
    }

    pub const fn display_label_zh(self) -> &'static str {
        match self {
            Self::Private => "仅自己可见",
            Self::Public => "公开",
        }
    }

    pub const fn display_label_en(self) -> &'static str {
        match self {
            Self::Private => "Private (Only Me)",
            Self::Public => "Public",
        }
    }
}

impl fmt::Display for ContentVisibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Authoritative terminal outcome rendered by the Fabushi AI moderation engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModerationOutcomeStatus {
    #[default]
    Approved,
    Rejected,
    PrivateExempt,
    TakenDown,
    DismissedNoViolation,
}

impl ModerationOutcomeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::PrivateExempt => "private_exempt",
            Self::TakenDown => "taken_down",
            Self::DismissedNoViolation => "dismissed_no_violation",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "approved" | "approve" => Some(Self::Approved),
            "rejected" | "reject" => Some(Self::Rejected),
            "private_exempt" | "privateexempt" => Some(Self::PrivateExempt),
            "taken_down" | "takendown" | "takedown" => Some(Self::TakenDown),
            "dismissed_no_violation" | "dismissednoviolation" | "no_violation" | "dismissed" => {
                Some(Self::DismissedNoViolation)
            }
            _ => None,
        }
    }

    pub const fn allows_publish(self) -> bool {
        matches!(self, Self::Approved | Self::PrivateExempt)
    }
}

impl fmt::Display for ModerationOutcomeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Individual structured violation detected by Stage-1 preflight or Stage-2 AI review.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModerationViolationDto {
    pub code: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub dimension: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_path: Option<String>,
    #[serde(default)]
    pub message_zh: String,
    #[serde(default)]
    pub message_en: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation_hint: Option<String>,
}

/// Per-dimension score breakdown (0..=100) produced by a specialized domain AI reviewer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModerationDimensionScoreDto {
    pub dimension: String,
    pub score: u8,
    #[serde(default)]
    pub weight: u8,
    #[serde(default)]
    pub rationale: String,
}

/// Full structured verdict returned by the Fabushi single-kernel AI moderation engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModerationVerdictDto {
    pub rubric_version: String,
    pub domain: ModerationContentDomain,
    pub reviewer_name: String,
    pub model_id: String,
    pub content_sha256: String,
    pub outcome: ModerationOutcomeStatus,
    pub overall_score: u8,
    pub confidence: f32,
    #[serde(default)]
    pub violations: Vec<ModerationViolationDto>,
    #[serde(default)]
    pub dimension_scores: Vec<ModerationDimensionScoreDto>,
    #[serde(default)]
    pub summary_zh: String,
    #[serde(default)]
    pub summary_en: String,
    #[serde(default)]
    pub remediation_hints: Vec<String>,
    #[serde(default)]
    pub reviewed_at_ms: i64,
}

/// Standardized community reporting reason categories across all 10 public domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportReasonCategory {
    IllegalOrHarmful,
    NsfwOrViolence,
    ScamOrFraud,
    CopyrightOrImpersonation,
    MalwareOrPrivacy,
    HarassmentOrHate,
    SpamOrLowQuality,
    #[default]
    Other,
}

impl ReportReasonCategory {
    pub const ALL: [Self; 8] = [
        Self::IllegalOrHarmful,
        Self::NsfwOrViolence,
        Self::ScamOrFraud,
        Self::CopyrightOrImpersonation,
        Self::MalwareOrPrivacy,
        Self::HarassmentOrHate,
        Self::SpamOrLowQuality,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IllegalOrHarmful => "illegal_or_harmful",
            Self::NsfwOrViolence => "nsfw_or_violence",
            Self::ScamOrFraud => "scam_or_fraud",
            Self::CopyrightOrImpersonation => "copyright_or_impersonation",
            Self::MalwareOrPrivacy => "malware_or_privacy",
            Self::HarassmentOrHate => "harassment_or_hate",
            Self::SpamOrLowQuality => "spam_or_low_quality",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let normalized: String = raw
            .trim()
            .chars()
            .map(|c| {
                if c == '-' || c == ' ' {
                    '_'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        match normalized.as_str() {
            "illegal_or_harmful" | "illegal" | "harmful" => Some(Self::IllegalOrHarmful),
            "nsfw_or_violence" | "nsfw" | "violence" | "explicit" => Some(Self::NsfwOrViolence),
            "scam_or_fraud" | "scam" | "fraud" | "phishing" => Some(Self::ScamOrFraud),
            "copyright_or_impersonation" | "copyright" | "impersonation" | "ip" | "plagiarism" => {
                Some(Self::CopyrightOrImpersonation)
            }
            "malware_or_privacy" | "malware" | "privacy" | "security" | "xss" => {
                Some(Self::MalwareOrPrivacy)
            }
            "harassment_or_hate" | "harassment" | "hate" | "abuse" | "doxxing" => {
                Some(Self::HarassmentOrHate)
            }
            "spam_or_low_quality" | "spam" | "low_quality" => Some(Self::SpamOrLowQuality),
            "other" => Some(Self::Other),
            _ => None,
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::IllegalOrHarmful => "违法违规或危险有害内容",
            Self::NsfwOrViolence => "色情低俗、血腥暴力或极端内容",
            Self::ScamOrFraud => "诈骗、钓鱼或虚假欺诈",
            Self::CopyrightOrImpersonation => "侵权盗版或品牌/身份冒充",
            Self::MalwareOrPrivacy => "恶意代码、隐私窃取或安全漏洞",
            Self::HarassmentOrHate => "骚扰攻击、仇恨言论或人肉开盒",
            Self::SpamOrLowQuality => "垃圾营销、刷屏或恶意低质内容",
            Self::Other => "其他违规原因",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::IllegalOrHarmful => "Illegal or dangerous harmful content",
            Self::NsfwOrViolence => "NSFW, graphic violence, or extremism",
            Self::ScamOrFraud => "Scam, phishing, or financial fraud",
            Self::CopyrightOrImpersonation => "Copyright piracy or impersonation",
            Self::MalwareOrPrivacy => "Malware, privacy violation, or security abuse",
            Self::HarassmentOrHate => "Harassment, hate speech, or doxxing",
            Self::SpamOrLowQuality => "Spam, flooding, or malicious low quality",
            Self::Other => "Other policy violation",
        }
    }
}

impl fmt::Display for ReportReasonCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Request payload for `POST /api/v1/fabushi/moderation/report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitContentReportRequest {
    pub domain: ModerationContentDomain,
    pub target_id: String,
    #[serde(default)]
    pub reason_category: ReportReasonCategory,
    #[serde(default)]
    pub reason_detail: String,
    #[serde(default)]
    pub evidence_urls: Vec<String>,
}

/// Response payload for `POST /api/v1/fabushi/moderation/report`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmitContentReportResponse {
    pub report_id: String,
    pub status: ModerationOutcomeStatus,
    pub takedown_applied: bool,
    pub verdict: ModerationVerdictDto,
    pub billed_to_reporter: bool,
    pub billed_model_id: String,
    pub notification_sent: bool,
    #[serde(default)]
    pub message_zh: String,
    #[serde(default)]
    pub message_en: String,
}

/// Persisted community report record returned by `GET /api/v1/fabushi/moderation/reports/mine`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentReportDto {
    pub report_id: String,
    pub domain: ModerationContentDomain,
    pub target_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_title: Option<String>,
    pub reporter_user_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_user_id: Option<i64>,
    pub reason_category: ReportReasonCategory,
    #[serde(default)]
    pub reason_detail: String,
    pub content_sha256: String,
    pub status: ModerationOutcomeStatus,
    pub takedown_applied: bool,
    pub billed_model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ModerationVerdictDto>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at_ms: Option<i64>,
}

/// Response wrapper for `GET /api/v1/fabushi/moderation/reports/mine`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentReportsListResponse {
    #[serde(default)]
    pub reports: Vec<ContentReportDto>,
    #[serde(default)]
    pub total: usize,
}

/// Persisted moderation audit record returned by `GET /api/v1/fabushi/moderation/audits/mine`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModerationAuditDto {
    pub audit_id: String,
    pub domain: ModerationContentDomain,
    pub target_id: String,
    /// `"publish_review"` or `"report_investigation"`.
    pub mode: String,
    pub actor_user_id: i64,
    pub billed_user_id: i64,
    #[serde(default)]
    pub visibility: ContentVisibility,
    pub model_id: String,
    pub content_sha256: String,
    pub outcome: ModerationOutcomeStatus,
    pub overall_score: u8,
    pub confidence: f32,
    #[serde(default)]
    pub summary_zh: String,
    #[serde(default)]
    pub summary_en: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ModerationVerdictDto>,
    pub created_at_ms: i64,
}

/// Response wrapper for `GET /api/v1/fabushi/moderation/audits/mine`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModerationAuditsListResponse {
    #[serde(default)]
    pub audits: Vec<ModerationAuditDto>,
    #[serde(default)]
    pub total: usize,
}

/// Request payload for toggling visibility (`private` <-> `public`) on any publishable item.
///
/// Transitioning `private -> public` triggers the specialized official AI reviewer billed to the author.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateContentVisibilityRequest {
    pub visibility: ContentVisibility,
}

/// Response payload after updating visibility (including the AI verdict if `private -> public` triggered review).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateContentVisibilityResponse {
    pub domain: ModerationContentDomain,
    pub target_id: String,
    pub visibility: ContentVisibility,
    pub moderation_triggered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<ModerationVerdictDto>,
    #[serde(default)]
    pub message_zh: String,
    #[serde(default)]
    pub message_en: String,
}

/// Official curated model descriptor exposed by `GET /api/v1/fabushi/moderation/models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialModerationModelDescriptorDto {
    pub model_id: String,
    pub vendor: String,
    pub display_name: String,
    pub cost_tier: String,
    pub rationale: String,
    pub input_per_million_micros: i64,
    pub output_per_million_micros: i64,
    pub context_window: u64,
    #[serde(default)]
    pub supported_domains: Vec<ModerationContentDomain>,
}

/// Per-domain designated official model routing & pass thresholds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialModerationDomainPolicyDto {
    pub domain: ModerationContentDomain,
    pub display_name_zh: String,
    pub display_name_en: String,
    pub reviewer_persona_zh: String,
    pub reviewer_persona_en: String,
    pub primary_model_id: String,
    #[serde(default)]
    pub fallback_model_ids: Vec<String>,
    pub min_overall_score: u8,
    pub min_safety_score: u8,
}

/// Response payload for `GET /api/v1/fabushi/moderation/models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficialModerationModelsResponse {
    pub rubric_version: String,
    pub reviewer_bot_user_id: i64,
    pub reviewer_bot_username: String,
    pub reviewer_bot_display_name: String,
    #[serde(default)]
    pub official_models: Vec<OfficialModerationModelDescriptorDto>,
    #[serde(default)]
    pub domain_policies: Vec<OfficialModerationDomainPolicyDto>,
    pub local_and_byok_allowed: bool,
    pub free_models_allowed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_ten_domains_roundtrip_and_have_bilingual_personas() {
        assert_eq!(ModerationContentDomain::ALL.len(), 10);
        for domain in ModerationContentDomain::ALL {
            let wire = serde_json::to_string(&domain).expect("serialize domain");
            let parsed: ModerationContentDomain =
                serde_json::from_str(&wire).expect("deserialize domain");
            assert_eq!(parsed, domain);
            assert_eq!(ModerationContentDomain::parse(domain.as_str()), Some(domain));
            assert!(!domain.display_name_zh().is_empty());
            assert!(!domain.display_name_en().is_empty());
            assert!(domain.reviewer_persona_zh().contains("AI 审核员"));
            assert!(domain.reviewer_persona_en().contains("AI Reviewer"));
            assert!(domain.min_overall_score() >= 80);
            assert_eq!(domain.min_safety_score(), 90);
        }
        assert_eq!(
            ModerationContentDomain::parse("miniapp"),
            Some(ModerationContentDomain::MiniApp)
        );
        assert_eq!(
            ModerationContentDomain::parse("goods"),
            Some(ModerationContentDomain::Product)
        );
    }

    #[test]
    fn visibility_defaults_to_public_and_roundtrips_private() {
        assert_eq!(ContentVisibility::default(), ContentVisibility::Public);
        assert!(ContentVisibility::Private.is_private());
        assert!(ContentVisibility::Public.is_public());
        assert_eq!(
            serde_json::to_string(&ContentVisibility::Private).unwrap(),
            "\"private\""
        );
        assert_eq!(
            serde_json::from_str::<ContentVisibility>("\"private\"").unwrap(),
            ContentVisibility::Private
        );
        assert_eq!(
            ContentVisibility::parse("仅自己可见"),
            Some(ContentVisibility::Private)
        );
    }

    #[test]
    fn verdict_and_report_dtos_roundtrip() {
        let verdict = ModerationVerdictDto {
            rubric_version: MODERATION_RUBRIC_VERSION_V1.to_string(),
            domain: ModerationContentDomain::Music,
            reviewer_name: ModerationContentDomain::Music
                .reviewer_persona_zh()
                .to_string(),
            model_id: "gemini-2.5-flash".to_string(),
            content_sha256: "a".repeat(64),
            outcome: ModerationOutcomeStatus::Approved,
            overall_score: 94,
            confidence: 0.93,
            violations: vec![],
            dimension_scores: vec![ModerationDimensionScoreDto {
                dimension: "safety_compliance".to_string(),
                score: 98,
                weight: 30,
                rationale: "Clean original instrumental and safe lyrics.".to_string(),
            }],
            summary_zh: "内容安全合规，已通过音乐专用 AI 审核并自动上架。".to_string(),
            summary_en: "Content passed dedicated Music AI moderation and is published.".to_string(),
            remediation_hints: vec![],
            reviewed_at_ms: 1_765_000_000_000,
        };
        let resp = SubmitContentReportResponse {
            report_id: "rep_01".to_string(),
            status: ModerationOutcomeStatus::DismissedNoViolation,
            takedown_applied: false,
            verdict: verdict.clone(),
            billed_to_reporter: true,
            billed_model_id: "gemini-2.5-flash".to_string(),
            notification_sent: true,
            message_zh: "经 AI 审核复核，未发现违规。".to_string(),
            message_en: "Reviewed by AI moderator; no policy violation confirmed.".to_string(),
        };
        let json = serde_json::to_string(&resp).expect("serialize report resp");
        let parsed: SubmitContentReportResponse =
            serde_json::from_str(&json).expect("deserialize report resp");
        assert_eq!(parsed, resp);
        assert_eq!(FABUSHI_MODERATION_BOT_USER_ID, 777_030);
        assert_eq!(FABUSHI_MODERATION_BOT_USERNAME, "FabushiReviewBot");
    }
}
