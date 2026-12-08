//! Desktop composite [`FeedGenerationDriver`] unifying local `FabushiBotHost` providers
//! (OAuth subscriptions, local Ollama, 3-tier memory, Honcho, MCP, zero-config web search)
//! with seamless authenticated server fallback (`POST /api/v1/fabushi/feed/generate`) when
//! the user configured API-key providers on the server or while local vault bootstrap is pending.
//!
//! Strictly fail-closed: if neither local nor server has a real configured AI provider, returns
//! `Err(FeedDriverError::Unavailable(..))` and NEVER fabricates posts.

use std::sync::Arc;

use async_trait::async_trait;
use fabushi_harness::feed::{
    FeedActionKind, FeedAttachmentCard, FeedAuthorIdentity, FeedCardTone, FeedChecklistItem,
    FeedContextGatherRequest, FeedDriverError, FeedExternalContext, FeedGenerationDriver,
    FeedIconKind, FeedPost, FeedPreviewCard, FeedSeverity, FeedSignalKind, FeedSourceLink,
    FeedTriggerKind,
};
use fabushi_harness::scheduler::FabushiScheduler;
use fabushi_harness::workflows::FabushiWorkflowService;
use gpui_telegram_agent::FabushiFeedDriverImpl;
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
use gpui_telegram_client::{HttpClientError, TelegramClient};
use gpui_telegram_proto::fabushi_harness_contracts::{
    FabushiFeedAttachmentCardDto, FabushiFeedGenerateRequest, FabushiFeedPostDto,
};
use parking_lot::RwLock;

/// Live Desktop feed driver installed on `FabushiLocalHarness::feed_service()`.
///
/// Dynamically observes `shared_local_fabushi`, `workflow_service`, `scheduler`, `user_id`,
/// `language_id`, and `author_identity` so late-booted local hosts, account switches, bot renames,
/// and locale changes take effect immediately without stale handles.
pub struct DesktopCompositeFeedDriver {
    shared_local_fabushi: Arc<RwLock<Option<Arc<FabushiBotHost>>>>,
    workflow_service: Arc<RwLock<Option<Arc<FabushiWorkflowService>>>>,
    scheduler: Arc<RwLock<Option<Arc<FabushiScheduler>>>>,
    client: Arc<TelegramClient>,
    user_id: Arc<RwLock<Option<String>>>,
    language_id: Arc<RwLock<String>>,
    author_identity: Arc<RwLock<Option<FeedAuthorIdentity>>>,
}

impl std::fmt::Debug for DesktopCompositeFeedDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopCompositeFeedDriver")
            .field("has_local_host", &self.shared_local_fabushi.read().is_some())
            .field("has_workflow_service", &self.workflow_service.read().is_some())
            .field("has_scheduler", &self.scheduler.read().is_some())
            .field("user_id", &self.user_id.read().as_deref())
            .field("language_id", &self.language_id.read().as_str())
            .field(
                "author_bot_id",
                &self.author_identity.read().as_ref().and_then(|a| a.bot_id),
            )
            .finish()
    }
}

impl DesktopCompositeFeedDriver {
    pub fn new(
        shared_local_fabushi: Arc<RwLock<Option<Arc<FabushiBotHost>>>>,
        client: Arc<TelegramClient>,
        user_id: Option<String>,
        language_id: impl Into<String>,
    ) -> Self {
        Self {
            shared_local_fabushi,
            workflow_service: Arc::new(RwLock::new(None)),
            scheduler: Arc::new(RwLock::new(None)),
            client,
            user_id: Arc::new(RwLock::new(
                user_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            )),
            language_id: Arc::new(RwLock::new(language_id.into())),
            author_identity: Arc::new(RwLock::new(None)),
        }
    }

    /// Attaches local [`FabushiWorkflowService`] and [`FabushiScheduler`] handles so real
    /// workflow failures, human checkpoints, and scheduled jobs feed directly into signal triage.
    pub fn attach_harness_services(
        &self,
        workflow_service: Arc<FabushiWorkflowService>,
        scheduler: Arc<FabushiScheduler>,
    ) {
        *self.workflow_service.write() = Some(workflow_service);
        *self.scheduler.write() = Some(scheduler);
    }

    pub fn set_user_id(&self, user_id: Option<String>) {
        *self.user_id.write() = user_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    pub fn set_language_id(&self, language_id: impl Into<String>) {
        let trimmed = language_id.into().trim().to_string();
        if !trimmed.is_empty() {
            *self.language_id.write() = trimmed;
        }
    }

    pub fn set_author_identity(&self, identity: Option<FeedAuthorIdentity>) {
        *self.author_identity.write() = identity;
    }

    fn resolve_author_identity(&self) -> Option<FeedAuthorIdentity> {
        self.author_identity.read().clone()
    }

    fn build_local_driver(&self) -> Option<FabushiFeedDriverImpl> {
        let host = self.shared_local_fabushi.read().clone()?;
        let engine = host.engine_for_bot(None);
        let mut driver = FabushiFeedDriverImpl::new(engine);
        if let Some(wf) = self.workflow_service.read().clone() {
            driver = driver.with_workflow_service(wf);
        }
        if let Some(sched) = self.scheduler.read().clone() {
            driver = driver.with_scheduler(sched);
        }
        if let Some(uid) = self.user_id.read().clone() {
            driver = driver.with_user_id(uid);
        }
        let lang = self.language_id.read().clone();
        if !lang.trim().is_empty() {
            driver = driver.with_preferred_language(lang);
        }
        if let Some(author) = self.resolve_author_identity() {
            driver = driver.with_author_identity(author);
        }
        Some(driver)
    }

    fn can_attempt_server_fallback(&self) -> bool {
        if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
            return false;
        }
        self.client.token().is_some()
    }

    fn no_provider_error(&self) -> FeedDriverError {
        let is_zh = self
            .language_id
            .read()
            .to_ascii_lowercase()
            .starts_with("zh");
        let msg = if is_zh {
            "未检测到已配置的 AI 订阅或模型供应商，无法生成动态。请在「设置 → AI 订阅与模型供应商」配置真实供应商或订阅后重试。"
        } else {
            "No configured AI provider or subscription is available for Fabushi Feed. Configure a provider in Settings → AI Subscriptions & Providers and retry."
        };
        FeedDriverError::Unavailable(msg.to_string())
    }
}

#[async_trait]
impl FeedGenerationDriver for DesktopCompositeFeedDriver {
    fn author_identity(&self) -> Option<FeedAuthorIdentity> {
        self.resolve_author_identity()
    }

    fn is_provider_ready(&self) -> bool {
        self.build_local_driver()
            .is_some_and(|driver| driver.is_provider_ready())
            || self.can_attempt_server_fallback()
    }

    fn prefers_fallback_generation(&self) -> bool {
        let has_local = self
            .build_local_driver()
            .is_some_and(|driver| driver.has_usable_local_provider());
        !has_local && self.can_attempt_server_fallback()
    }

    async fn gather_context(
        &self,
        req: &FeedContextGatherRequest,
    ) -> Result<FeedExternalContext, FeedDriverError> {
        let Some(driver) = self.build_local_driver() else {
            return Err(self.no_provider_error());
        };
        driver.gather_context(req).await
    }

    async fn synthesize_post(
        &self,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<String, FeedDriverError> {
        let Some(driver) = self.build_local_driver() else {
            return Err(self.no_provider_error());
        };
        driver.synthesize_post(system_prompt, user_prompt).await
    }

    async fn fallback_generate_post(
        &self,
        req: &FeedContextGatherRequest,
        _now_ms: i64,
    ) -> Result<Option<FeedPost>, FeedDriverError> {
        if !self.can_attempt_server_fallback() {
            return Ok(None);
        }
        let lang = self.language_id.read().clone();
        let brief_trimmed = req.brief.trim();
        let brief_override = (!brief_trimmed.is_empty()).then(|| brief_trimmed.to_string());
        let preferred_bot_id = self.resolve_author_identity().and_then(|a| a.bot_id);
        let api_req = FabushiFeedGenerateRequest {
            topic_instruction: req
                .topic_instruction
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            brief_text: brief_override,
            preferred_language: (!lang.trim().is_empty()).then_some(lang.clone()),
            bot_id: preferred_bot_id,
        };

        match self
            .client
            .fabushi_feed_generate_with_active_token(&api_req)
            .await
        {
            Ok(resp) => {
                if let Some(dto) = resp.post {
                    return Ok(Some(feed_post_from_dto(dto)));
                }
                let reason = resp
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        if lang.to_ascii_lowercase().starts_with("zh") {
                            "暂未发现需要新增的新动态，可尝试修改 Brief 或输入指定主题重试。"
                                .to_string()
                        } else {
                            "No fresh post was produced; try refining your Brief or specifying a topic."
                                .to_string()
                        }
                    });
                Err(FeedDriverError::Failed(reason))
            }
            Err(HttpClientError::Api { status: 503, message }) => {
                let clean = message.trim();
                if clean.is_empty() {
                    Err(self.no_provider_error())
                } else {
                    Err(FeedDriverError::Unavailable(clean.to_string()))
                }
            }
            Err(HttpClientError::Unauthorized(_)) => Ok(None),
            Err(err) => {
                let is_zh = lang.to_ascii_lowercase().starts_with("zh");
                let msg = if is_zh {
                    format!("生成动态失败：{err}")
                } else {
                    format!("Failed to generate feed post: {err}")
                };
                Err(FeedDriverError::Failed(msg))
            }
        }
    }
}

fn parse_card_tone(raw: &str) -> FeedCardTone {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" | "urgent" | "danger" | "error" => FeedCardTone::Critical,
        "soon" | "upcoming" => FeedCardTone::Soon,
        "warning" | "warn" | "amber" => FeedCardTone::Warning,
        "success" | "ok" | "done" => FeedCardTone::Success,
        _ => FeedCardTone::Info,
    }
}

fn attachment_card_from_dto(dto: FabushiFeedAttachmentCardDto) -> FeedAttachmentCard {
    match dto {
        FabushiFeedAttachmentCardDto::Deadline {
            title,
            subtitle,
            due_at_ms,
            month_label,
            day_number,
            weekday_label,
            time_label,
            tone,
            action_url,
        } => FeedAttachmentCard::Deadline {
            title,
            subtitle,
            due_at_ms,
            month_label,
            day_number,
            weekday_label,
            time_label,
            tone: parse_card_tone(&tone),
            action_url,
        },
        FabushiFeedAttachmentCardDto::Status {
            badge_label,
            title,
            subtitle,
            meta_left,
            meta_right,
            tone,
            action_url,
        } => FeedAttachmentCard::Status {
            badge_label,
            title,
            subtitle,
            meta_left,
            meta_right,
            tone: parse_card_tone(&tone),
            action_url,
        },
        FabushiFeedAttachmentCardDto::Checklist {
            title,
            items,
            action_url,
        } => FeedAttachmentCard::Checklist {
            title,
            items: items
                .into_iter()
                .map(|it| FeedChecklistItem {
                    label: it.label,
                    done: it.done,
                })
                .collect(),
            action_url,
        },
    }
}

pub(crate) fn feed_post_from_dto(dto: FabushiFeedPostDto) -> FeedPost {
    let signal_kind = FeedSignalKind::from_str_lossy(&dto.signal_kind);
    let severity = FeedSeverity::from_str_lossy(&dto.severity);
    let icon_kind = if dto.icon_kind.trim().is_empty() {
        FeedIconKind::infer_from_legacy_icon_and_kind(&dto.icon, signal_kind)
    } else {
        FeedIconKind::from_str_lossy(&dto.icon_kind)
    };
    FeedPost {
        id: dto.id,
        title: dto.title,
        body: dto.body,
        icon: dto.icon,
        category: dto.category,
        why_shown: dto.why_shown,
        signal_kind,
        severity,
        icon_kind,
        attachment_cards: dto
            .attachment_cards
            .into_iter()
            .map(attachment_card_from_dto)
            .collect(),
        source_origin: dto.source_origin,
        dedup_key: dto.dedup_key,
        dismissed: dto.dismissed,
        target_chat_hint: dto.target_chat_hint,
        source_links: dto
            .source_links
            .into_iter()
            .map(|l| FeedSourceLink {
                label: l.label,
                url: l.url,
                domain: l.domain,
            })
            .collect(),
        preview_cards: dto
            .preview_cards
            .into_iter()
            .map(|c| FeedPreviewCard {
                title: c.title,
                excerpt: c.excerpt,
                url: c.url,
                site_name: c.site_name,
                domain: c.domain,
                image_url: c.image_url,
            })
            .collect(),
        action_kind: FeedActionKind::parse(&dto.action_kind),
        action_label: dto.action_label,
        action_prompt: dto.action_prompt,
        deadline_at_ms: dto.deadline_at_ms,
        is_read: dto.is_read,
        is_liked: dto.is_liked,
        is_bookmarked: dto.is_bookmarked,
        is_reposted: dto.is_reposted,
        like_count: dto.like_count,
        reply_count: dto.reply_count,
        repost_count: dto.repost_count,
        manual_rank: dto.manual_rank,
        author_name: dto.author_name,
        author_bot_id: dto.author_bot_id,
        author_agent_id: dto.author_agent_id,
        author_handle: dto.author_handle,
        author_avatar_shape: dto.author_avatar_shape,
        author_avatar_color: dto.author_avatar_color,
        author_avatar_url: dto.author_avatar_url,
        trigger_kind: FeedTriggerKind::parse(&dto.trigger_kind),
        created_at_ms: dto.created_at_ms,
        updated_at_ms: dto.updated_at_ms,
        deleted_at_ms: None,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_telegram_client::ClientConfig;

    #[std::prelude::v1::test]
    fn feed_post_from_dto_preserves_bot_author_and_engagement_fields() {
        let dto = FabushiFeedPostDto {
            id: "post-42".to_string(),
            title: "Rust 1.90 发布要点".to_string(),
            body: "编译器增量构建提速并优化诊断信息。".to_string(),
            icon: "🦀".to_string(),
            category: "tech".to_string(),
            why_shown: "Matches Rust engineering interests".to_string(),
            source_links: Vec::new(),
            preview_cards: Vec::new(),
            action_kind: "discuss".to_string(),
            action_label: "讨论".to_string(),
            action_prompt: None,
            deadline_at_ms: None,
            is_read: false,
            is_liked: true,
            is_bookmarked: true,
            is_reposted: true,
            like_count: 5,
            reply_count: 2,
            repost_count: 1,
            manual_rank: None,
            author_name: "法布施研究助手".to_string(),
            author_bot_id: Some(777_001),
            author_agent_id: Some("research-bot".to_string()),
            author_handle: Some("research_bot".to_string()),
            author_avatar_shape: Some("plush:nexo".to_string()),
            author_avatar_color: Some("#3f7ee8".to_string()),
            author_avatar_url: Some("https://cdn.example.com/bot.png".to_string()),
            trigger_kind: "on_demand".to_string(),
            created_at_ms: 1_765_000_000_000,
            updated_at_ms: 1_765_000_000_100,
            signal_kind: "workflow_alert".to_string(),
            severity: "high".to_string(),
            icon_kind: "git_deploy".to_string(),
            attachment_cards: vec![FabushiFeedAttachmentCardDto::Status {
                badge_label: "Build".to_string(),
                title: "Rust 1.90 CI".to_string(),
                subtitle: "Incremental build improved".to_string(),
                meta_left: Some("cargo".to_string()),
                meta_right: Some("ok".to_string()),
                tone: "success".to_string(),
                action_url: Some("https://blog.rust-lang.org".to_string()),
            }],
            source_origin: Some("workflow:rust-ci".to_string()),
            dedup_key: Some("rust-1.90".to_string()),
            dismissed: false,
            target_chat_hint: Some("b:777001".to_string()),
        };

        let post = feed_post_from_dto(dto);
        assert_eq!(post.author_bot_id, Some(777_001));
        assert_eq!(post.author_agent_id.as_deref(), Some("research-bot"));
        assert_eq!(post.author_name, "法布施研究助手");
        assert_eq!(post.author_handle.as_deref(), Some("research_bot"));
        assert_eq!(post.author_avatar_shape.as_deref(), Some("plush:nexo"));
        assert_eq!(post.author_avatar_color.as_deref(), Some("#3f7ee8"));
        assert_eq!(
            post.author_avatar_url.as_deref(),
            Some("https://cdn.example.com/bot.png")
        );
        assert!(post.is_liked);
        assert!(post.is_bookmarked);
        assert!(post.is_reposted);
        assert_eq!(post.like_count, 5);
        assert_eq!(post.reply_count, 2);
        assert_eq!(post.repost_count, 1);
        assert_eq!(post.signal_kind, FeedSignalKind::WorkflowAlert);
        assert_eq!(post.severity, FeedSeverity::High);
        assert_eq!(post.icon_kind, FeedIconKind::GitDeploy);
        assert_eq!(post.attachment_cards.len(), 1);
        assert_eq!(post.source_origin.as_deref(), Some("workflow:rust-ci"));
        assert_eq!(post.dedup_key.as_deref(), Some("rust-1.90"));
        assert!(!post.dismissed);
        assert_eq!(post.target_chat_hint.as_deref(), Some("b:777001"));
    }

    #[std::prelude::v1::test]
    fn is_provider_ready_fails_closed_when_unconfigured() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let client = Arc::new(
            TelegramClient::open_with_dir(ClientConfig::default(), tmp.path())
                .expect("open isolated TelegramClient"),
        );
        let shared_host = Arc::new(RwLock::new(None));
        let driver = DesktopCompositeFeedDriver::new(shared_host, client, None, "zh-CN");
        assert!(
            !driver.is_provider_ready(),
            "driver must fail closed (false) when neither local host nor server auth token is present"
        );
    }
}
