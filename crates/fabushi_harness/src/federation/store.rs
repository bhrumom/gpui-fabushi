//! Persistent Layer-1 [`FabushiFederationService`] orchestrating:
//! - External website onboarding ("1 Website = 1 Fabushi Bot + Skills + Ecosystem Content")
//! - Static security scanning of every federated Skill via [`crate::skills::scan_skill_content`]
//! - Automatic synchronization into [`crate::server_ops::FabushiBotsOps`] (`BotRecord`)
//! - Local-first 128-dim personalized + multi-source diversity Swipe Feed ranking
//! - Conversion of external MiniApps & Games into canonical [`FabushiAppManifestV1`] records

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use chrono::Utc;
use gpui_telegram_proto::miniapp_package_contracts::FabushiAppManifestV1;
use serde_json::{Value, json};

use crate::feed::reco_embed::{cosine_128, embed_text_128, is_nonzero_vec_128};
use crate::feed::store::FeedStore;
use crate::security::SafeHttpClient;
use crate::server_ops::{CreateBotInput, FabushiBotsOps, PatchBotInput, ServerOpsError};
use crate::skills::scan_skill_content;
use crate::storage::FabushiStateDb;

use super::discovery::{
    build_federation_http_client, discover_site, invoke_readonly_skill_endpoint,
};
use super::types::{
    DiscoveredSiteBundle, FederatedEcosystemApp, FederatedFeedItem, FederatedFeedQuery,
    FederatedSiteRecord, FederatedSkillSpec, FederationError, MAX_ITEMS_PER_FEDERATED_SITE,
    SiteOnboardingReport, SkillInvocationResult,
};

const SITE_KV_PREFIX: &str = "fed:site:";
const ITEMS_KV_PREFIX: &str = "fed:items:";

/// Unified Layer-1 service managing decentralized external Site-as-a-Bot integrations.
pub struct FabushiFederationService {
    state_db: Arc<FabushiStateDb>,
    bots: Option<Arc<FabushiBotsOps>>,
}

impl FabushiFederationService {
    /// Creates a federation service backed by `state_db` and optionally synchronized with
    /// [`FabushiBotsOps`] so every connected website registers a real `BotRecord`.
    pub fn new(state_db: Arc<FabushiStateDb>, bots: Option<Arc<FabushiBotsOps>>) -> Self {
        Self { state_db, bots }
    }

    /// Performs live read-only auto-discovery on any public URL without mutating local state.
    pub async fn discover(&self, raw_url: &str) -> Result<DiscoveredSiteBundle, FederationError> {
        let client = build_federation_http_client()?;
        discover_site(&client, raw_url).await
    }

    /// Discovers, security-scans, persists, and binds a website as a Fabushi Site-as-a-Bot
    /// together with its Skills, MiniApps/Games, and Swipe Feed items.
    pub async fn connect_site(&self, raw_url: &str) -> Result<SiteOnboardingReport, FederationError> {
        let client = build_federation_http_client()?;
        let bundle = discover_site(&client, raw_url).await?;
        self.onboard_bundle(bundle)
    }

    /// Re-syncs an already connected website by domain, refreshing its Bot Skills, Apps, and items.
    pub async fn sync_site(&self, domain: &str) -> Result<SiteOnboardingReport, FederationError> {
        let existing = self.get_site(domain)?;
        let client = build_federation_http_client()?;
        let bundle = discover_site(&client, &existing.input_url).await?;
        self.onboard_bundle(bundle)
    }

    /// Persists an already discovered [`DiscoveredSiteBundle`], running static security scans on
    /// all Skills and synchronizing the associated `BotRecord` in [`FabushiBotsOps`].
    pub fn onboard_bundle(
        &self,
        bundle: DiscoveredSiteBundle,
    ) -> Result<SiteOnboardingReport, FederationError> {
        let now_ms = Utc::now().timestamp_millis();
        let domain = bundle.bot.domain.trim().to_ascii_lowercase();
        let existing = self.get_site(&domain).ok();

        let (accepted_skills, blocked_slugs) = screen_skills(&bundle.bot, &bundle.skills);
        let mut items = bundle.items;
        items.truncate(MAX_ITEMS_PER_FEDERATED_SITE);

        let record = FederatedSiteRecord {
            domain: domain.clone(),
            origin: bundle.bot.origin.clone(),
            input_url: bundle.input_url,
            discovery_tier: bundle.discovery_tier,
            bot: bundle.bot,
            skills: accepted_skills,
            blocked_skill_slugs: blocked_slugs,
            apps: bundle.apps,
            channels: bundle.channels,
            fetch_policy: bundle.fetch_policy,
            item_count: items.len(),
            ucp_version: bundle.ucp_version,
            last_etag: bundle.etag,
            last_error: None,
            connected_at_ms: existing.map_or(now_ms, |e| e.connected_at_ms),
            last_synced_at_ms: now_ms,
        };

        self.save_site_record(&record)?;
        self.save_site_items(&domain, &items)?;
        self.sync_site_bot_record(&record)?;

        let sample_items = items.iter().take(6).cloned().collect();
        Ok(SiteOnboardingReport {
            bot_id: record.bot.bot_id.clone(),
            skills_bound: record.skills.len(),
            skills_blocked: record.blocked_skill_slugs.len(),
            apps_registered: record.apps.len(),
            items_ingested: items.len(),
            site: record,
            sample_items,
        })
    }

    /// Lists all connected federated websites sorted by most recently synced first.
    pub fn list_sites(&self) -> Result<Vec<FederatedSiteRecord>, FederationError> {
        let pairs = self.state_db.kv_list_prefix(SITE_KV_PREFIX)?;
        let mut out = Vec::with_capacity(pairs.len());
        for (_, raw) in pairs {
            if let Ok(rec) = serde_json::from_str::<FederatedSiteRecord>(&raw) {
                out.push(rec);
            }
        }
        out.sort_by(|a, b| b.last_synced_at_ms.cmp(&a.last_synced_at_ms));
        Ok(out)
    }

    /// Retrieves one connected federated site by lowercase domain (e.g. `sarvakosa.com`).
    pub fn get_site(&self, domain: &str) -> Result<FederatedSiteRecord, FederationError> {
        let key = site_key(domain);
        let Some(raw) = self.state_db.kv_get(&key)? else {
            return Err(FederationError::NotFound {
                domain: normalize_domain_key(domain),
            });
        };
        Ok(serde_json::from_str(&raw)?)
    }

    /// Removes a connected website, its cached Swipe Feed items, and its synchronized `BotRecord`.
    pub fn remove_site(&self, domain: &str) -> Result<bool, FederationError> {
        let normalized = normalize_domain_key(domain);
        let existing = self.get_site(&normalized).ok();
        let removed_site = self.state_db.kv_delete(&site_key(&normalized))?;
        let _ = self.state_db.kv_delete(&items_key(&normalized))?;
        if let Some(rec) = existing
            && let Some(bots) = &self.bots
        {
            match bots.delete_bot(&rec.bot.bot_id) {
                Ok(_) | Err(ServerOpsError::NotFound(_)) => {}
                Err(err) => {
                    tracing::warn!(
                        bot_id = %rec.bot.bot_id,
                        domain = %normalized,
                        error = %err,
                        "Failed removing linked Site-as-a-Bot record"
                    );
                }
            }
        }
        Ok(removed_site)
    }

    /// Returns unified, decentralized Swipe Feed items across all connected sites, ranked by:
    /// 1. Local 128-dim [`crate::feed::UserInterestProfile`] + optional `interest_query` cosine match
    /// 2. Recency + rich interactive/commerce priority
    /// 3. Multi-source round-robin diversity so no single website monopolizes the feed.
    pub fn list_feed_items(
        &self,
        query: &FederatedFeedQuery,
    ) -> Result<Vec<FederatedFeedItem>, FederationError> {
        let limit = query.limit.unwrap_or(60).clamp(1, 200);
        let domain_filter = query
            .domain
            .as_deref()
            .map(normalize_domain_key)
            .filter(|s| !s.is_empty());

        let mut raw_items: Vec<FederatedFeedItem> = Vec::new();
        if let Some(ref dom) = domain_filter {
            raw_items.extend(self.load_site_items(dom)?);
        } else {
            for (_, raw) in self.state_db.kv_list_prefix(ITEMS_KV_PREFIX)? {
                if let Ok(mut batch) = serde_json::from_str::<Vec<FederatedFeedItem>>(&raw) {
                    raw_items.append(&mut batch);
                }
            }
        }

        if let Some(kind_filter) = query.kind {
            raw_items.retain(|it| it.kind == kind_filter);
        }
        if raw_items.is_empty() {
            return Ok(Vec::new());
        }

        let query_vec = query
            .interest_query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(embed_text_128);
        let profile = FeedStore::new(Arc::clone(&self.state_db))
            .get_user_interest_profile()
            .ok();

        let mut scored: Vec<(f32, FederatedFeedItem)> = raw_items
            .into_iter()
            .map(|item| {
                let score = score_federated_item(&item, query_vec.as_ref(), profile.as_ref());
                (score, item)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.published_at_ms.cmp(&a.1.published_at_ms))
        });

        // Interleave across source domains when browsing multiple sites for healthy diversity.
        let diversified = if domain_filter.is_some() {
            scored.into_iter().map(|(_, it)| it).take(limit).collect()
        } else {
            interleave_by_domain(scored, limit)
        };
        Ok(diversified)
    }

    /// Lists all external MiniApps, Web Games & 3D Scenes contributed by connected sites as
    /// canonical [`FabushiAppManifestV1`] manifests.
    pub fn list_ecosystem_apps(
        &self,
    ) -> Result<Vec<(FederatedSiteRecord, FederatedEcosystemApp, FabushiAppManifestV1)>, FederationError>
    {
        let sites = self.list_sites()?;
        let mut out = Vec::new();
        for site in sites {
            for app in &site.apps {
                let manifest = app.to_fabushi_app_manifest_v1(&site.bot);
                out.push((site.clone(), app.clone(), manifest));
            }
        }
        Ok(out)
    }

    /// Executes a controlled, same-origin, read-only `GET` Skill declared by a connected Site Bot.
    pub async fn invoke_site_skill(
        &self,
        domain: &str,
        skill_slug: &str,
        query_value: Option<&str>,
    ) -> Result<SkillInvocationResult, FederationError> {
        let client = build_federation_http_client()?;
        self.invoke_site_skill_with_client(&client, domain, skill_slug, query_value)
            .await
    }

    pub async fn invoke_site_skill_with_client(
        &self,
        client: &SafeHttpClient,
        domain: &str,
        skill_slug: &str,
        query_value: Option<&str>,
    ) -> Result<SkillInvocationResult, FederationError> {
        let site = self.get_site(domain)?;
        let target_slug = skill_slug.trim();
        let skill = site
            .skills
            .iter()
            .find(|s| s.slug.eq_ignore_ascii_case(target_slug))
            .ok_or_else(|| FederationError::SkillNotFound {
                domain: site.domain.clone(),
                slug: target_slug.to_string(),
            })?;
        invoke_readonly_skill_endpoint(client, &site.bot, skill, query_value).await
    }

    fn save_site_record(&self, rec: &FederatedSiteRecord) -> Result<(), FederationError> {
        let raw = serde_json::to_string(rec)?;
        self.state_db.kv_set(&site_key(&rec.domain), &raw)?;
        Ok(())
    }

    fn save_site_items(
        &self,
        domain: &str,
        items: &[FederatedFeedItem],
    ) -> Result<(), FederationError> {
        let raw = serde_json::to_string(items)?;
        self.state_db.kv_set(&items_key(domain), &raw)?;
        Ok(())
    }

    fn load_site_items(&self, domain: &str) -> Result<Vec<FederatedFeedItem>, FederationError> {
        match self.state_db.kv_get(&items_key(domain))? {
            Some(raw) => Ok(serde_json::from_str(&raw)?),
            None => Ok(Vec::new()),
        }
    }

    fn sync_site_bot_record(&self, site: &FederatedSiteRecord) -> Result<(), FederationError> {
        let Some(bots) = &self.bots else {
            return Ok(());
        };
        let skill_slugs: Vec<String> = site.skills.iter().map(|s| s.slug.clone()).collect();
        let mut metadata: BTreeMap<String, Value> = BTreeMap::new();
        metadata.insert("federated_site".to_string(), Value::Bool(true));
        metadata.insert("domain".to_string(), Value::String(site.domain.clone()));
        metadata.insert("origin".to_string(), Value::String(site.origin.clone()));
        metadata.insert("handle".to_string(), Value::String(site.bot.handle.clone()));
        metadata.insert(
            "discovery_tier".to_string(),
            Value::String(site.discovery_tier.as_str().to_string()),
        );
        metadata.insert(
            "skills".to_string(),
            serde_json::to_value(&site.skills).unwrap_or_else(|_| json!([])),
        );
        metadata.insert(
            "apps".to_string(),
            serde_json::to_value(&site.apps).unwrap_or_else(|_| json!([])),
        );
        metadata.insert("item_count".to_string(), json!(site.item_count));

        match bots.get_bot(&site.bot.bot_id) {
            Ok(_) => {
                bots.patch_bot(
                    &site.bot.bot_id,
                    PatchBotInput {
                        name: Some(site.bot.display_name.clone()),
                        agent: Some("federated_site".to_string()),
                        soul_md: Some(site.bot.soul_md.clone()),
                        avatar: site.bot.avatar_url.clone(),
                        avatar_color: Some("#0EA5E9".to_string()),
                        skill_projects: Some(skill_slugs),
                        metadata: Some(metadata),
                    },
                )?;
            }
            Err(ServerOpsError::NotFound(_)) => {
                bots.create_bot(CreateBotInput {
                    id: Some(site.bot.bot_id.clone()),
                    name: site.bot.display_name.clone(),
                    agent: Some("federated_site".to_string()),
                    soul_md: Some(site.bot.soul_md.clone()),
                    avatar: site.bot.avatar_url.clone(),
                    avatar_color: Some("#0EA5E9".to_string()),
                    skill_projects: skill_slugs,
                    metadata,
                })?;
            }
            Err(err) => return Err(FederationError::ServerOps(err)),
        }
        Ok(())
    }
}

/// Screens every candidate Skill through [`scan_skill_content`] (fail-closed on `Blocked`).
fn screen_skills(
    bot: &super::types::FederatedBotIdentity,
    candidates: &[FederatedSkillSpec],
) -> (Vec<FederatedSkillSpec>, Vec<String>) {
    let mut accepted = Vec::new();
    let mut blocked = Vec::new();
    for skill in candidates {
        let rendered = skill.render_skill_md(bot);
        let report = scan_skill_content(&rendered);
        if report.is_blocked() {
            tracing::warn!(
                domain = %bot.domain,
                skill_slug = %skill.slug,
                reasons = ?report.blocking_reasons(),
                "Blocked unsafe federated site skill during onboarding"
            );
            blocked.push(skill.slug.clone());
        } else if !accepted.iter().any(|s: &FederatedSkillSpec| s.slug == skill.slug) {
            accepted.push(skill.clone());
        }
    }
    (accepted, blocked)
}

fn score_federated_item(
    item: &FederatedFeedItem,
    query_vec: Option<&[f32; 128]>,
    profile: Option<&crate::feed::UserInterestProfile>,
) -> f32 {
    let mut score = match item.kind {
        super::types::FederatedItemKind::Game | super::types::FederatedItemKind::Scene3d => 0.35,
        super::types::FederatedItemKind::MiniApp => 0.30,
        super::types::FederatedItemKind::Product => 0.28,
        super::types::FederatedItemKind::Media | super::types::FederatedItemKind::Knowledge => 0.25,
        super::types::FederatedItemKind::Moment => 0.20,
    };
    if item.media.stage_url.is_some() {
        score += 0.08;
    }
    if item.media.audio_url.is_some() || item.media.video_url.is_some() {
        score += 0.06;
    }

    let text = format!(
        "{} {} {} {}",
        item.title,
        item.summary,
        item.tags.join(" "),
        item.bot_name
    );
    let vec = embed_text_128(&text);

    if let Some(qv) = query_vec {
        score += cosine_128(&vec, qv).max(0.0) * 1.25;
    }
    if let Some(prof) = profile {
        if let Ok(short) = <&[f32; 128]>::try_from(prof.short_term_vec.as_slice())
            && is_nonzero_vec_128(short)
        {
            score += cosine_128(&vec, short).max(0.0) * 0.45;
        }
        if let Ok(long) = <&[f32; 128]>::try_from(prof.long_term_vec.as_slice())
            && is_nonzero_vec_128(long)
        {
            score += cosine_128(&vec, long).max(0.0) * 0.35;
        }
        if let Ok(neg) = <&[f32; 128]>::try_from(prof.negative_vec.as_slice())
            && is_nonzero_vec_128(neg)
        {
            score -= cosine_128(&vec, neg).max(0.0) * 0.70;
        }
    }
    score
}

fn interleave_by_domain(
    scored: Vec<(f32, FederatedFeedItem)>,
    limit: usize,
) -> Vec<FederatedFeedItem> {
    let mut queues: BTreeMap<String, VecDeque<FederatedFeedItem>> = BTreeMap::new();
    let mut domain_order: Vec<String> = Vec::new();
    for (_, item) in scored {
        if !queues.contains_key(&item.source_domain) {
            domain_order.push(item.source_domain.clone());
        }
        queues
            .entry(item.source_domain.clone())
            .or_default()
            .push_back(item);
    }
    let mut out = Vec::with_capacity(limit);
    while out.len() < limit {
        let mut progressed = false;
        for dom in &domain_order {
            if out.len() >= limit {
                break;
            }
            if let Some(q) = queues.get_mut(dom)
                && let Some(item) = q.pop_front()
            {
                out.push(item);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

fn normalize_domain_key(domain: &str) -> String {
    let trimmed = domain.trim().to_ascii_lowercase();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(&trimmed);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .trim()
        .to_string()
}

fn site_key(domain: &str) -> String {
    format!("{SITE_KV_PREFIX}{}", normalize_domain_key(domain))
}

fn items_key(domain: &str) -> String {
    format!("{ITEMS_KV_PREFIX}{}", normalize_domain_key(domain))
}
