use super::*;

/// Classify a turn into `Fast`, `Standard`, or `Deep` without an external classifier model.
pub fn classify_intent(
    prompt_preview: &str,
    messages_count: usize,
    tools_count: usize,
) -> IntentTier {
    let trimmed = prompt_preview.trim();
    let lower = trimmed.to_ascii_lowercase();
    let chars = trimmed.chars().count();

    let deep_keywords = [
        "architecture",
        "refactor",
        "debug",
        "analyze",
        "proof",
        "theorem",
        "implement",
        "design",
        "security",
        "架构",
        "重构",
        "深入",
        "推理",
        "证明",
        "调试",
        "设计",
        "分析",
    ];
    if chars > 600
        || (tools_count >= 5 && chars > 120)
        || deep_keywords
            .iter()
            .any(|kw| trimmed.contains(kw) || lower.contains(kw))
    {
        return IntentTier::Deep;
    }

    let fast_keywords = [
        "translate",
        "summarize",
        "hello",
        "hi",
        "ping",
        "翻译",
        "总结",
        "你好",
        "简述",
    ];
    if chars <= 160
        && tools_count == 0
        && messages_count <= 4
        && (chars <= 48
            || fast_keywords
                .iter()
                .any(|kw| trimmed.contains(kw) || lower.contains(kw)))
    {
        return IntentTier::Fast;
    }

    IntentTier::Standard
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RoutingError {
    #[error("Routing group '{0}' not found")]
    GroupNotFound(String),
    #[error("Routing group cycle detected involving '{0}'")]
    CycleDetected(String),
    #[error("Routing group nesting exceeded max depth {0}")]
    MaxDepthExceeded(usize),
    #[error("Routing group '{0}' has no enabled members")]
    NoEnabledMembers(String),
}

/// Concrete resolved `(provider_id, model)` candidate produced by resolving a group or target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRouteTarget {
    pub provider_id: String,
    pub model: String,
    pub strategy: RoutingStrategy,
    pub reason: String,
}

pub fn split_target_spec(target: &str, default_provider: &str) -> (String, String) {
    let trimmed = target.trim();
    if let Some((prov, model)) = trimmed.split_once('/') {
        let p = prov.trim();
        let m = model.trim();
        if !p.is_empty() && !m.is_empty() {
            return (p.to_string(), m.to_string());
        }
    }
    (default_provider.to_string(), trimmed.to_string())
}

pub(super) const MAX_GROUP_DEPTH: usize = 4;

pub(super) fn flatten_group_members(
    group_id: &str,
    groups: &HashMap<String, RoutingGroup>,
    depth: usize,
    visiting: &mut HashSet<String>,
    out: &mut Vec<RoutingGroupMember>,
) -> Result<(), RoutingError> {
    if depth >= MAX_GROUP_DEPTH {
        return Err(RoutingError::MaxDepthExceeded(MAX_GROUP_DEPTH));
    }
    let clean_id = group_id
        .trim()
        .strip_prefix("group/")
        .unwrap_or(group_id.trim());
    if !visiting.insert(clean_id.to_string()) {
        return Err(RoutingError::CycleDetected(clean_id.to_string()));
    }
    let group = groups
        .get(clean_id)
        .ok_or_else(|| RoutingError::GroupNotFound(clean_id.to_string()))?;

    for member in &group.members {
        if !member.enabled || member.target.trim().is_empty() {
            continue;
        }
        let target = member.target.trim();
        if let Some(nested) = target.strip_prefix("group/") {
            flatten_group_members(nested, groups, depth + 1, visiting, out)?;
        } else {
            out.push(member.clone());
        }
    }

    visiting.remove(clean_id);
    Ok(())
}

/// Resolve an ordered list of candidate `(provider_id, model)` targets for a `RoutingGroup`.
#[allow(clippy::too_many_arguments)]
pub fn resolve_group_targets(
    group_id: &str,
    groups: &HashMap<String, RoutingGroup>,
    metrics: &mut RouteRuntimeMetrics,
    default_provider_id: &str,
    session_key: Option<&str>,
    prompt_preview: &str,
    messages_count: usize,
    tools_count: usize,
    now_ms: i64,
) -> Result<Vec<ResolvedRouteTarget>, RoutingError> {
    let clean_id = group_id
        .trim()
        .strip_prefix("group/")
        .unwrap_or(group_id.trim());
    let group = groups
        .get(clean_id)
        .ok_or_else(|| RoutingError::GroupNotFound(clean_id.to_string()))?;

    let mut visited = HashSet::new();
    let mut flat = Vec::new();
    flatten_group_members(clean_id, groups, 0, &mut visited, &mut flat)?;
    if flat.is_empty() {
        return Err(RoutingError::NoEnabledMembers(clean_id.to_string()));
    }

    let pool_key = format!("group/{clean_id}");
    let intent = classify_intent(prompt_preview, messages_count, tools_count);
    let intent_target = match intent {
        IntentTier::Fast => group
            .intent_fast_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|m| (m, "intent_fast")),
        IntentTier::Deep => group
            .intent_deep_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|m| (m, "intent_deep")),
        IntentTier::Standard => None,
    };

    let is_cooled = |target: &str, m: &RouteRuntimeMetrics| -> bool {
        m.seats
            .get(target)
            .is_some_and(|s| s.is_in_cooldown(now_ms))
            || m.circuit_breaker.is_in_rest(target, now_ms)
    };

    // Check session affinity first (only if target still exists and is not cooled down)
    let mut pinned_first: Option<(String, String)> = None;
    if intent_target.is_none() && group.sticky_ttl_ms > 0 {
        if let Some(sess) = session_key.map(str::trim).filter(|s| !s.is_empty()) {
            let aff_key = format!("{sess}::{pool_key}");
            if let Some(entry) = metrics.session_affinity.get(&aff_key) {
                if now_ms < entry.expires_at_ms {
                    let exists = flat.iter().any(|m| m.target == entry.target);
                    let in_cooldown = is_cooled(&entry.target, metrics);
                    if exists && !in_cooldown {
                        pinned_first = Some((entry.target.clone(), "session_affinity".to_string()));
                    }
                }
            }
        }
    }

    let mut ordered_indices: Vec<usize> = (0..flat.len()).collect();
    match group.strategy {
        RoutingStrategy::Order => {}
        RoutingStrategy::Rotate => {
            let cursor = metrics.rotate_cursor.get(&pool_key).copied().unwrap_or(0) % flat.len();
            ordered_indices.rotate_left(cursor);
            if intent_target.is_none() && pinned_first.is_none() {
                metrics
                    .rotate_cursor
                    .insert(pool_key.clone(), (cursor + 1) % flat.len());
            }
        }
        RoutingStrategy::Usage => {
            ordered_indices.sort_by(|&a, &b| {
                let sa = metrics.seats.get(&flat[a].target);
                let sb = metrics.seats.get(&flat[b].target);
                let ca = is_cooled(&flat[a].target, metrics);
                let cb = is_cooled(&flat[b].target, metrics);
                let ua = sa.map(|s| s.decayed_usage(now_ms)).unwrap_or(0.0);
                let ub = sb.map(|s| s.decayed_usage(now_ms)).unwrap_or(0.0);
                ca.cmp(&cb)
                    .then_with(|| ua.total_cmp(&ub))
                    .then_with(|| a.cmp(&b))
            });
        }
        RoutingStrategy::Pace => {
            ordered_indices.sort_by(|&a, &b| {
                let sa = metrics.seats.get(&flat[a].target);
                let sb = metrics.seats.get(&flat[b].target);
                let ca = is_cooled(&flat[a].target, metrics);
                let cb = is_cooled(&flat[b].target, metrics);
                let score = |m: Option<&RouteSeatMetrics>| -> f64 {
                    let Some(seat) = m else { return 0.0 };
                    let urgency = if seat.reset_at_ms > now_ms {
                        let rem = ((seat.reset_at_ms - now_ms) as f64) / 3_600_000.0;
                        seat.quota_used_pct + rem.min(24.0) * 0.5
                    } else {
                        seat.quota_used_pct
                    };
                    urgency + seat.decayed_usage(now_ms) * 0.001
                };
                ca.cmp(&cb)
                    .then_with(|| score(sa).total_cmp(&score(sb)))
                    .then_with(|| a.cmp(&b))
            });
        }
        RoutingStrategy::Cheapest => {
            ordered_indices.sort_by(|&a, &b| {
                let ma = &flat[a];
                let mb = &flat[b];
                let ca = is_cooled(&ma.target, metrics);
                let cb = is_cooled(&mb.target, metrics);
                let price = |m: &RoutingGroupMember| -> f64 {
                    if m.free {
                        0.0
                    } else {
                        m.input_cost_per_1m.unwrap_or(5.0) + m.output_cost_per_1m.unwrap_or(15.0)
                    }
                };
                ca.cmp(&cb)
                    .then_with(|| price(ma).total_cmp(&price(mb)))
                    .then_with(|| a.cmp(&b))
            });
        }
        RoutingStrategy::Fastest => {
            ordered_indices.sort_by(|&a, &b| {
                let ma = &flat[a];
                let mb = &flat[b];
                let sa = metrics.seats.get(&ma.target);
                let sb = metrics.seats.get(&mb.target);
                let ca = is_cooled(&ma.target, metrics);
                let cb = is_cooled(&mb.target, metrics);

                let latency_score = |s: Option<&RouteSeatMetrics>| -> f64 {
                    let Some(seat) = s else { return 500.0 };
                    let base_latency = seat.ttft_ms.or(seat.last_latency_ms).unwrap_or(500) as f64;
                    let tps_bonus = seat
                        .tps
                        .map(|rate| (rate / 50.0).min(5.0) * 20.0)
                        .unwrap_or(0.0);
                    (base_latency - tps_bonus).max(1.0)
                };

                let la = latency_score(sa);
                let lb = latency_score(sb);

                ca.cmp(&cb)
                    .then_with(|| la.total_cmp(&lb))
                    .then_with(|| a.cmp(&b))
            });
        }
        RoutingStrategy::Drain => {
            let pinned_target = metrics.drain_pinned.get(&pool_key).cloned();
            let valid_pinned = pinned_target.and_then(|pt| {
                let pos = flat.iter().position(|m| m.target == pt)?;
                let cooled = is_cooled(&pt, metrics)
                    || metrics
                        .seats
                        .get(&pt)
                        .is_some_and(|s| s.quota_used_pct >= 99.5);
                (!cooled).then_some(pos)
            });
            let chosen_pos = valid_pinned.unwrap_or_else(|| {
                flat.iter()
                    .position(|m| {
                        !is_cooled(&m.target, metrics)
                            && !metrics
                                .seats
                                .get(&m.target)
                                .is_some_and(|s| s.quota_used_pct >= 99.5)
                    })
                    .unwrap_or(0)
            });
            metrics
                .drain_pinned
                .insert(pool_key.clone(), flat[chosen_pos].target.clone());
            ordered_indices.sort_by_key(|&idx| usize::from(idx != chosen_pos));
        }
        RoutingStrategy::Smart => {
            ordered_indices.sort_by(|&a, &b| {
                let ma = &flat[a];
                let mb = &flat[b];
                let sa = metrics.seats.get(&ma.target);
                let sb = metrics.seats.get(&mb.target);
                let smart_cost =
                    |m: &RoutingGroupMember, seat: Option<&RouteSeatMetrics>| -> (u8, f64) {
                        let cooled = is_cooled(&m.target, metrics);
                        let tier = if cooled {
                            2
                        } else if seat.is_some_and(|s| s.quota_used_pct >= 90.0) {
                            1
                        } else {
                            0
                        };
                        let weight = m.weight.max(1) as f64;
                        let load = seat.map(|s| s.decayed_usage(now_ms)).unwrap_or(0.0) / weight;
                        let free_bonus = if m.free { -1000.0 } else { 0.0 };
                        (tier, load + free_bonus)
                    };
                let (ta, la) = smart_cost(ma, sa);
                let (tb, lb) = smart_cost(mb, sb);
                ta.cmp(&tb)
                    .then_with(|| la.total_cmp(&lb))
                    .then_with(|| a.cmp(&b))
            });
        }
    }

    let strategy_reason = match group.strategy {
        RoutingStrategy::Smart => "smart_score",
        RoutingStrategy::Order => "order",
        RoutingStrategy::Rotate => "rotate",
        RoutingStrategy::Usage => "least_usage",
        RoutingStrategy::Pace => "pace",
        RoutingStrategy::Cheapest => "cheapest",
        RoutingStrategy::Drain => "drain",
        RoutingStrategy::Fastest => "fastest_latency",
    };

    let mut out = Vec::new();
    let mut push_unique = |target_str: &str, reason: &str| {
        let (provider_id, model) = split_target_spec(target_str, default_provider_id);
        if !model.is_empty()
            && !out
                .iter()
                .any(|r: &ResolvedRouteTarget| r.provider_id == provider_id && r.model == model)
        {
            out.push(ResolvedRouteTarget {
                provider_id,
                model,
                strategy: group.strategy,
                reason: reason.to_string(),
            });
        }
    };

    // Intent fast/deep override has highest priority if configured on the group
    if let Some((override_m, override_reason)) = intent_target {
        push_unique(override_m, override_reason);
    }

    if let Some((ref affinity_target, ref aff_reason)) = pinned_first {
        push_unique(affinity_target, aff_reason);
    }

    for idx in ordered_indices {
        push_unique(&flat[idx].target, strategy_reason);
    }

    if let (Some(sess), Some(primary)) = (
        session_key.map(str::trim).filter(|s| !s.is_empty()),
        out.first(),
    ) {
        if group.sticky_ttl_ms > 0 {
            let aff_key = format!("{sess}::{pool_key}");
            metrics.session_affinity.insert(
                aff_key,
                SessionAffinityEntry {
                    target: format!("{}/{}", primary.provider_id, primary.model),
                    expires_at_ms: now_ms.saturating_add(group.sticky_ttl_ms),
                },
            );
        }
    }

    Ok(out)
}

/// Parse an HTTP `Retry-After` header value (integer seconds or RFC 7231 HTTP-date).
pub fn parse_retry_after_header(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs);
    }

    let now_ts = chrono::Utc::now().timestamp();
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(trimmed) {
        let diff = dt.timestamp().saturating_sub(now_ts);
        return Some(diff.max(0) as u64);
    }

    for fmt in [
        "%a, %d %b %Y %H:%M:%S GMT",
        "%a, %d %b %Y %H:%M:%S UTC",
        "%A, %d-%b-%y %H:%M:%S GMT",
        "%a %b %e %H:%M:%S %Y",
    ] {
        if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            let diff = ndt.and_utc().timestamp().saturating_sub(now_ts);
            return Some(diff.max(0) as u64);
        }
    }

    // Fallback for HTTP-dates where weekday prefix is present (even if weekday mismatches calendar):
    // strip leading "<day>, " and parse "%d %b %Y %H:%M:%S [GMT|UTC]".
    if let Some((_wkday, rest)) = trimmed.split_once(',') {
        let rest_trim = rest.trim();
        for fmt in [
            "%d %b %Y %H:%M:%S GMT",
            "%d %b %Y %H:%M:%S UTC",
            "%d-%b-%y %H:%M:%S GMT",
            "%d-%b-%y %H:%M:%S UTC",
        ] {
            if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(rest_trim, fmt) {
                let diff = ndt.and_utc().timestamp().saturating_sub(now_ts);
                return Some(diff.max(0) as u64);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circuit_breaker_classifies_vertex_dsq_and_per_minute_429_as_rate_rest_not_hour_quota_rest() {
        let mut cb = CircuitBreaker::default();
        let now_ms = 1_700_000_000_000i64;
        let vertex_err = r#"Provider rate limited (HTTP 429): {"error":{"code":429,"message":"Resource exhausted. Please try again later. Please refer to https://cloud.google.com/vertex-ai/generative-ai/docs/error-code-429 for more details.","status":"RESOURCE_EXHAUSTED"}}"#;
        let rest = cb
            .record_upstream_error(
                "google_vertex:user@gmail.com/gemini-4-neon",
                "google_vertex:user@gmail.com",
                429,
                vertex_err,
                None,
                None,
                now_ms,
            )
            .expect("ok")
            .expect("rest state");
        assert_eq!(rest.kind, RestKind::RateRest);
        assert_eq!(rest.until_ms - now_ms, BASE_RATE_REST_MS);

        let rpm_quota_err = "Quota exceeded for quota metric aiplatform.googleapis.com/generate_content_requests_per_minute_per_project_per_base_model";
        let rest2 = cb
            .record_upstream_error(
                "google_vertex:user@gmail.com/gemini-2.5-flash",
                "google_vertex:user@gmail.com",
                429,
                rpm_quota_err,
                None,
                None,
                now_ms,
            )
            .expect("ok")
            .expect("rest state");
        assert_eq!(
            rest2.kind,
            RestKind::RateRest,
            "per-minute quota 429 must be transient RateRest, not 1-hour QuotaRest"
        );
        assert_eq!(rest2.until_ms - now_ms, BASE_RATE_REST_MS);
    }

    #[test]
    fn route_metrics_active_cooldown_and_sole_provider_cap_prevent_long_lockout() {
        let mut metrics = RouteRuntimeMetrics::default();
        let now_ms = 1_700_000_000_000i64;
        let seat = "google_vertex:user@gmail.com/gemini-4-neon";
        for _ in 0..6 {
            metrics.record_failure_disambiguated(
                seat,
                "google_vertex:user@gmail.com",
                429,
                "Resource exhausted. Please try again later.",
                None,
                None,
                now_ms,
            );
        }
        let (until_before, transient) = metrics
            .active_cooldown_info(seat, now_ms)
            .expect("cooldown active");
        assert!(transient);
        assert!(until_before - now_ms > 60_000);

        metrics.cap_transient_seat_cooldown(seat, now_ms + 15_000);
        let (until_after, transient_after) = metrics
            .active_cooldown_info(seat, now_ms)
            .expect("capped cooldown active");
        assert!(transient_after);
        assert_eq!(until_after - now_ms, 15_000);
    }

    #[test]
    fn active_cooldown_detail_preserves_usage_limit_quota_rest_diagnostics() {
        let mut metrics = RouteRuntimeMetrics::default();
        let now_ms = 1_700_000_000_000i64;
        let seat = "codex:alice@example.com/gpt-6.2-sol";
        metrics.record_failure_disambiguated(
            seat,
            "codex:alice@example.com",
            429,
            "You've reached your usage limit for gpt-6.2-sol",
            None,
            None,
            now_ms,
        );
        let detail = metrics
            .active_cooldown_detail(seat, now_ms)
            .expect("cooldown detail must be present");
        assert!(!detail.is_transient, "usage limit must enter non-transient QuotaRest");
        assert_eq!(detail.kind, Some(RestKind::QuotaRest));
        assert_eq!(detail.status, Some(429));
        assert!(
            detail
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("usage limit")),
            "detail must retain original upstream error: {:?}",
            detail.last_error
        );
    }
}

