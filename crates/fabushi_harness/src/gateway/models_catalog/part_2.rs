use super::*;

pub fn default_openai_chatgpt_allowlist() -> &'static [&'static str] {
    &[
        "gpt-5.4",
        "gpt-5.4-codex",
        "gpt-5.3-codex",
        "gpt-5.2",
        "gpt-5.2-codex",
        "gpt-5.1-codex",
        "gpt-5.1-codex-mini",
        "gpt-5",
        "gpt-5-mini",
        "gpt-4.1",
        "gpt-4o",
        "o3",
        "o4-mini",
    ]
}

pub fn default_openai_codex_allowlist() -> &'static [&'static str] {
    &[
        "gpt-6.2-sol",
        "gpt-6.1-sol",
        "gpt-6.1-terra",
        "gpt-5.4-codex",
        "gpt-5.3-codex",
        "gpt-5.2-codex",
        "gpt-5.1-codex",
        "gpt-5.1-codex-mini",
        "codex-mini-latest",
        "gpt-4o",
        "o3-mini",
    ]
}

impl ModelsDevV2Catalog {
    pub fn is_fresh(&self, now_ms: i64) -> bool {
        self.fetched_at_ms > 0
            && !self.providers.is_empty()
            && now_ms.saturating_sub(self.fetched_at_ms) < MODELS_DEV_CACHE_TTL_MS
    }

    pub fn to_compact_catalog(&self) -> CompactModelsCatalog {
        let mut providers = HashMap::new();
        for (prov_id, prov) in &self.providers {
            let mut entries: Vec<(String, String)> = prov
                .models
                .values()
                .filter(|m| !is_non_chat_utility_model(&m.id))
                .map(|m| (m.release_date.clone().unwrap_or_default(), m.id.clone()))
                .collect();
            entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            let mut unique = Vec::new();
            for (_, id) in entries {
                if !unique.contains(&id) {
                    unique.push(id);
                }
                if unique.len() >= 32 {
                    break;
                }
            }
            if !unique.is_empty() {
                providers.insert(prov_id.clone(), unique);
            }
        }
        CompactModelsCatalog {
            fetched_at_ms: self.fetched_at_ms,
            source: self.source.clone(),
            providers,
        }
    }

    pub fn allowlist(&self, key: &str) -> Vec<String> {
        if let Some(list) = self.subscription_allowlists.get(key)
            && !list.is_empty()
        {
            return list.clone();
        }
        match key {
            OPENAI_CHATGPT_ALLOWLIST_KEY => default_openai_chatgpt_allowlist()
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            OPENAI_CODEX_ALLOWLIST_KEY => default_openai_codex_allowlist()
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            _ => Vec::new(),
        }
    }
}

pub(super) fn default_subscription_allowlists_map() -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    map.insert(
        OPENAI_CHATGPT_ALLOWLIST_KEY.to_string(),
        default_openai_chatgpt_allowlist()
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    );
    map.insert(
        OPENAI_CODEX_ALLOWLIST_KEY.to_string(),
        default_openai_codex_allowlist()
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    );
    map
}

pub(super) fn json_str_vec(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_cost_v2(val: &Value) -> Option<ModelCostV2> {
    let obj = val.as_object()?;
    let input = obj.get("input").and_then(Value::as_f64);
    let output = obj.get("output").and_then(Value::as_f64);
    let reasoning = obj.get("reasoning").and_then(Value::as_f64);

    let cache = if let Some(cache_obj) = obj.get("cache").and_then(Value::as_object) {
        Some(ModelCacheCostV2 {
            read: cache_obj.get("read").and_then(Value::as_f64),
            write: cache_obj.get("write").and_then(Value::as_f64),
            write_5m: cache_obj
                .get("write_5m")
                .or_else(|| cache_obj.get("write5m"))
                .and_then(Value::as_f64),
            write_1h: cache_obj
                .get("write_1h")
                .or_else(|| cache_obj.get("write1h"))
                .and_then(Value::as_f64),
        })
    } else {
        // v1 fallback: flat cache_read / cache_write fields
        let read = obj.get("cache_read").and_then(Value::as_f64);
        let write = obj.get("cache_write").and_then(Value::as_f64);
        if read.is_some() || write.is_some() {
            Some(ModelCacheCostV2 {
                read,
                write,
                write_5m: None,
                write_1h: None,
            })
        } else {
            None
        }
    };

    let overrides = obj
        .get("overrides")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let o = item.as_object()?;
                    Some(ModelCostOverrideV2 {
                        context_over: o
                            .get("context_over")
                            .or_else(|| o.get("context"))
                            .and_then(Value::as_u64),
                        tier: o.get("tier").and_then(Value::as_str).map(ToOwned::to_owned),
                        input: o.get("input").and_then(Value::as_f64),
                        output: o.get("output").and_then(Value::as_f64),
                        cache_read: o.get("cache_read").and_then(Value::as_f64),
                        cache_write: o.get("cache_write").and_then(Value::as_f64),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mut multipliers = BTreeMap::new();
    if let Some(m_obj) = obj.get("multipliers").and_then(Value::as_object) {
        for (k, v) in m_obj {
            if let Some(f) = v.as_f64() {
                multipliers.insert(k.clone(), f);
            }
        }
    }

    Some(ModelCostV2 {
        input,
        output,
        reasoning,
        cache,
        overrides,
        multipliers,
    })
}

pub(super) fn parse_reasoning_capability(val: Option<&Value>) -> Option<ModelReasoningCapabilityV2> {
    match val? {
        Value::Bool(b) => Some(ModelReasoningCapabilityV2 {
            supported: *b,
            default_effort: None,
            efforts: Vec::new(),
            budget_tokens: None,
        }),
        Value::Object(map) => Some(ModelReasoningCapabilityV2 {
            supported: map
                .get("supported")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            default_effort: map
                .get("default")
                .or_else(|| map.get("default_effort"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            efforts: json_str_vec(map.get("efforts").or_else(|| map.get("levels"))),
            budget_tokens: map.get("budget_tokens").and_then(Value::as_u64),
        }),
        _ => None,
    }
}

pub(super) fn parse_model_v2(model_key: &str, model_val: &Value) -> ModelsDevModelV2 {
    let id = model_val
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_key)
        .to_string();
    let name = model_val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_string();
    let cost = model_val.get("cost").and_then(parse_cost_v2);
    let limit = model_val.get("limit").and_then(Value::as_object).map(|l| {
        ModelLimitV2 {
            context: l.get("context").and_then(Value::as_u64),
            input: l.get("input").and_then(Value::as_u64),
            output: l.get("output").and_then(Value::as_u64),
        }
    });

    let caps_obj = model_val.get("capabilities").and_then(Value::as_object);
    let reasoning = parse_reasoning_capability(
        caps_obj
            .and_then(|c| c.get("reasoning"))
            .or_else(|| model_val.get("reasoning")),
    );
    let capabilities = ModelCapabilitiesV2 {
        attachment: caps_obj
            .and_then(|c| c.get("attachment"))
            .or_else(|| model_val.get("attachment"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        reasoning,
        temperature: caps_obj
            .and_then(|c| c.get("temperature"))
            .or_else(|| model_val.get("temperature"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        tool_call: caps_obj
            .and_then(|c| c.get("tool_call").or_else(|| c.get("tools")))
            .or_else(|| model_val.get("tool_call"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        structured_output: caps_obj
            .and_then(|c| c.get("structured_output"))
            .or_else(|| model_val.get("structured_output"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        interleaved: caps_obj
            .and_then(|c| c.get("interleaved"))
            .or_else(|| model_val.get("interleaved"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        service_tiers: json_str_vec(
            caps_obj
                .and_then(|c| c.get("service_tier").or_else(|| c.get("service_tiers")))
                .or_else(|| model_val.get("service_tiers")),
        ),
    };

    let modalities = model_val
        .get("modalities")
        .and_then(Value::as_object)
        .map(|m| ModelModalitiesV2 {
            input: json_str_vec(m.get("input")),
            output: json_str_vec(m.get("output")),
        })
        .unwrap_or_else(|| ModelModalitiesV2 {
            input: vec!["text".to_string()],
            output: vec!["text".to_string()],
        });

    let api = model_val.get("api").and_then(|a| match a {
        Value::String(url) => Some(ModelApiRouteV2 {
            url: Some(url.clone()),
            ..Default::default()
        }),
        Value::Object(m) => Some(ModelApiRouteV2 {
            url: m.get("url").and_then(Value::as_str).map(ToOwned::to_owned),
            npm: m.get("npm").and_then(Value::as_str).map(ToOwned::to_owned),
            protocol: m
                .get("protocol")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            path: m.get("path").and_then(Value::as_str).map(ToOwned::to_owned),
        }),
        _ => None,
    });

    ModelsDevModelV2 {
        id,
        name,
        family: model_val
            .get("family")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        release_date: model_val
            .get("release_date")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        last_updated: model_val
            .get("last_updated")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        open_weights: model_val
            .get("open_weights")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        status: model_val
            .get("status")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        cost,
        limit,
        capabilities,
        modalities,
        api,
    }
}

/// Parses `models.dev` v2 JSON (`https://models.dev/experimental/v2.0/api.json`) with
/// seamless fallback to v1 JSON (`https://models.dev/api.json`).
pub fn parse_models_dev_v2_json(raw: &str, now_ms: i64) -> Result<ModelsDevV2Catalog, String> {
    let root: Value =
        serde_json::from_str(raw).map_err(|e| format!("Failed to parse models.dev v2 JSON: {e}"))?;
    let Some(root_obj) = root.as_object() else {
        return Err("models.dev v2 JSON root must be an object".to_string());
    };

    let (providers_obj, is_v2_envelope) = match root_obj.get("providers").and_then(Value::as_object)
    {
        Some(p) => (p, true),
        None => (root_obj, false),
    };

    let mut detected_v2 = is_v2_envelope
        || root_obj
            .get("version")
            .and_then(Value::as_str)
            .is_some_and(|v| v.starts_with('2'));

    let mut providers = BTreeMap::new();
    for (prov_id, prov_val) in providers_obj {
        let Some(models_obj) = prov_val.get("models").and_then(Value::as_object) else {
            continue;
        };
        let mut models = BTreeMap::new();
        for (model_key, model_val) in models_obj {
            if model_val.get("capabilities").is_some()
                || model_val
                    .get("cost")
                    .and_then(|c| c.get("cache"))
                    .is_some()
            {
                detected_v2 = true;
            }
            let parsed = parse_model_v2(model_key, model_val);
            models.insert(parsed.id.clone(), parsed);
        }
        let prov = ModelsDevProviderV2 {
            id: prov_val
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(prov_id)
                .to_string(),
            name: prov_val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(prov_id)
                .to_string(),
            api: prov_val
                .get("api")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            npm: prov_val
                .get("npm")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            env: json_str_vec(prov_val.get("env")),
            doc: prov_val
                .get("doc")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            models,
        };
        providers.insert(prov_id.clone(), prov);
    }

    let mut subscription_allowlists = default_subscription_allowlists_map();
    if let Some(al_obj) = root_obj
        .get("subscription_allowlists")
        .or_else(|| root_obj.get("allowlists"))
        .and_then(Value::as_object)
    {
        for (k, v) in al_obj {
            let list = json_str_vec(Some(v));
            if !list.is_empty() {
                subscription_allowlists.insert(k.clone(), list);
            }
        }
    }

    Ok(ModelsDevV2Catalog {
        fetched_at_ms: now_ms,
        source: if detected_v2 {
            "models.dev/v2".to_string()
        } else {
            "models.dev/v1-fallback".to_string()
        },
        schema_version: if detected_v2 {
            "2.0".to_string()
        } else {
            "1.0".to_string()
        },
        providers,
        subscription_allowlists,
    })
}

pub(super) struct OfflineModelSpec<'a> {
    pub(super) id: &'a str,
    pub(super) name: &'a str,
    pub(super) release_date: &'a str,
    pub(super) input_cost: f64,
    pub(super) output_cost: f64,
    pub(super) cache_read: Option<f64>,
    pub(super) context: u64,
    pub(super) max_output: u64,
    pub(super) reasoning_efforts: &'a [&'a str],
    pub(super) tool_call: bool,
    pub(super) vision: bool,
}

pub(super) fn offline_model(spec: OfflineModelSpec<'_>) -> ModelsDevModelV2 {
    let mut input_mods = vec!["text".to_string()];
    if spec.vision {
        input_mods.push("image".to_string());
    }
    ModelsDevModelV2 {
        id: spec.id.to_string(),
        name: spec.name.to_string(),
        family: None,
        release_date: Some(spec.release_date.to_string()),
        last_updated: Some(spec.release_date.to_string()),
        open_weights: false,
        status: Some("active".to_string()),
        cost: Some(ModelCostV2 {
            input: Some(spec.input_cost),
            output: Some(spec.output_cost),
            reasoning: None,
            cache: spec.cache_read.map(|r| ModelCacheCostV2 {
                read: Some(r),
                write: None,
                write_5m: None,
                write_1h: None,
            }),
            overrides: Vec::new(),
            multipliers: BTreeMap::new(),
        }),
        limit: Some(ModelLimitV2 {
            context: Some(spec.context),
            input: Some(spec.context),
            output: Some(spec.max_output),
        }),
        capabilities: ModelCapabilitiesV2 {
            attachment: spec.vision,
            reasoning: if spec.reasoning_efforts.is_empty() {
                None
            } else {
                Some(ModelReasoningCapabilityV2 {
                    supported: true,
                    default_effort: Some(spec.reasoning_efforts[0].to_string()),
                    efforts: spec
                        .reasoning_efforts
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                    budget_tokens: None,
                })
            },
            temperature: true,
            tool_call: spec.tool_call,
            structured_output: true,
            interleaved: false,
            service_tiers: vec!["default".to_string()],
        },
        modalities: ModelModalitiesV2 {
            input: input_mods,
            output: vec!["text".to_string()],
        },
        api: None,
    }
}

/// Returns a curated bundled offline `models.dev` v2 snapshot covering Fabushi Cloud,
/// OpenCode Go, OpenAI, Anthropic, Google, GitHub Copilot, xAI, DeepSeek, and OpenRouter,
/// together with `openai-chatgpt` and `openai-codex` subscription allowlists.
pub fn bundled_offline_models_v2_catalog() -> ModelsDevV2Catalog {
    let mut providers = BTreeMap::new();

    let mut add_provider = |id: &str, name: &str, api: &str, models: Vec<ModelsDevModelV2>| {
        let mut map = BTreeMap::new();
        for m in models {
            map.insert(m.id.clone(), m);
        }
        providers.insert(
            id.to_string(),
            ModelsDevProviderV2 {
                id: id.to_string(),
                name: name.to_string(),
                api: Some(api.to_string()),
                npm: None,
                env: Vec::new(),
                doc: None,
                models: map,
            },
        );
    };

    add_provider(
        "fabushi",
        "Fabushi Cloud",
        "https://connect.ombhrum.com/api/v1/inference/openai/v1",
        vec![
            offline_model(OfflineModelSpec { id: "deepseek-chat", name: "DeepSeek V3", release_date: "2025-12-01", input_cost: 0.27, output_cost: 1.10, cache_read: Some(0.07), context: 128_000, max_output: 8_192, reasoning_efforts: &[], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "deepseek-reasoner", name: "DeepSeek R1", release_date: "2025-12-01", input_cost: 0.55, output_cost: 2.19, cache_read: Some(0.14), context: 128_000, max_output: 16_384, reasoning_efforts: &["medium", "high"], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "qwen3-coder-plus", name: "Qwen3 Coder Plus", release_date: "2026-02-01", input_cost: 0.40, output_cost: 1.60, cache_read: Some(0.10), context: 256_000, max_output: 16_384, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "glm-5", name: "GLM-5", release_date: "2026-03-01", input_cost: 0.50, output_cost: 2.00, cache_read: Some(0.10), context: 200_000, max_output: 16_384, reasoning_efforts: &["medium", "high"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "opencode",
        "OpenCode Go / Console",
        "https://opencode.ai/inference/go/v1",
        vec![
            offline_model(OfflineModelSpec { id: "big-pickle", name: "Big Pickle (Free)", release_date: "2026-01-15", input_cost: 0.0, output_cost: 0.0, cache_read: None, context: 200_000, max_output: 16_384, reasoning_efforts: &["medium"], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "deepseek-v4.1-flash-free", name: "DeepSeek V4.1 Flash Free", release_date: "2026-05-01", input_cost: 0.0, output_cost: 0.0, cache_read: None, context: 128_000, max_output: 8_192, reasoning_efforts: &[], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "kimi-k2.5", name: "Kimi K2.5", release_date: "2026-03-10", input_cost: 0.60, output_cost: 2.40, cache_read: Some(0.15), context: 256_000, max_output: 16_384, reasoning_efforts: &["medium", "high"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "openai",
        "OpenAI",
        "https://api.openai.com/v1",
        vec![
            offline_model(OfflineModelSpec { id: "gpt-5.4-codex", name: "GPT-5.4 Codex", release_date: "2026-06-01", input_cost: 2.50, output_cost: 10.00, cache_read: Some(0.625), context: 400_000, max_output: 64_000, reasoning_efforts: &["low", "medium", "high", "xhigh"], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "gpt-4o", name: "GPT-4o", release_date: "2024-05-13", input_cost: 2.50, output_cost: 10.00, cache_read: Some(1.25), context: 128_000, max_output: 16_384, reasoning_efforts: &[], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "o3", name: "o3", release_date: "2025-04-16", input_cost: 2.00, output_cost: 8.00, cache_read: Some(0.50), context: 200_000, max_output: 100_000, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "anthropic",
        "Anthropic",
        "https://api.anthropic.com/v1",
        vec![
            offline_model(OfflineModelSpec { id: "claude-opus-4-6", name: "Claude Opus 4.6", release_date: "2026-02-05", input_cost: 15.00, output_cost: 75.00, cache_read: Some(1.50), context: 200_000, max_output: 32_000, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", release_date: "2026-02-05", input_cost: 3.00, output_cost: 15.00, cache_read: Some(0.30), context: 200_000, max_output: 32_000, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "claude-haiku-4-5", name: "Claude Haiku 4.5", release_date: "2025-10-15", input_cost: 0.80, output_cost: 4.00, cache_read: Some(0.08), context: 200_000, max_output: 16_384, reasoning_efforts: &["low", "medium"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "google",
        "Google",
        "https://generativelanguage.googleapis.com/v1beta",
        vec![
            offline_model(OfflineModelSpec { id: "gemini-2.5-pro", name: "Gemini 2.5 Pro", release_date: "2025-03-25", input_cost: 1.25, output_cost: 10.00, cache_read: Some(0.31), context: 1_048_576, max_output: 65_536, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "gemini-2.5-flash", name: "Gemini 2.5 Flash", release_date: "2025-04-17", input_cost: 0.15, output_cost: 0.60, cache_read: Some(0.0375), context: 1_048_576, max_output: 65_536, reasoning_efforts: &["low", "medium"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "github-copilot",
        "GitHub Copilot",
        "https://api.githubcopilot.com",
        vec![
            offline_model(OfflineModelSpec { id: "gpt-4.1", name: "GPT-4.1 (Copilot)", release_date: "2025-04-14", input_cost: 0.0, output_cost: 0.0, cache_read: None, context: 128_000, max_output: 16_384, reasoning_efforts: &[], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6 (Copilot)", release_date: "2026-02-05", input_cost: 0.0, output_cost: 0.0, cache_read: None, context: 200_000, max_output: 32_000, reasoning_efforts: &["medium"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "xai",
        "xAI",
        "https://api.x.ai/v1",
        vec![
            offline_model(OfflineModelSpec { id: "grok-4", name: "Grok 4", release_date: "2025-07-09", input_cost: 3.00, output_cost: 15.00, cache_read: Some(0.75), context: 256_000, max_output: 32_000, reasoning_efforts: &["medium", "high"], tool_call: true, vision: true }),
        ],
    );

    ModelsDevV2Catalog {
        fetched_at_ms: 0,
        source: "bundled-offline".to_string(),
        schema_version: "2.0".to_string(),
        providers,
        subscription_allowlists: default_subscription_allowlists_map(),
    }
}

/// Fetches the `models.dev` v2 catalog (`https://models.dev/experimental/v2.0/api.json`),
/// automatically falling back to v1 (`https://models.dev/api.json`), stale disk cache,
/// and finally [`bundled_offline_models_v2_catalog`].
pub async fn fetch_models_dev_v2_catalog(
    client: &reqwest::Client,
    cache_path: Option<&Path>,
    force_refresh: bool,
) -> Result<ModelsDevV2Catalog, String> {
    fetch_models_dev_v2_catalog_from_urls(
        client,
        MODELS_DEV_V2_API_URL,
        MODELS_DEV_API_URL,
        cache_path,
        force_refresh,
    )
    .await
}

pub async fn fetch_models_dev_v2_catalog_from_urls(
    client: &reqwest::Client,
    v2_url: &str,
    v1_fallback_url: &str,
    cache_path: Option<&Path>,
    force_refresh: bool,
) -> Result<ModelsDevV2Catalog, String> {
    let now_ms = Utc::now().timestamp_millis();

    let stale_cache = cache_path.and_then(|p| {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|raw| serde_json::from_str::<ModelsDevV2Catalog>(&raw).ok())
    });

    if !force_refresh
        && let Some(ref cached) = stale_cache
        && cached.is_fresh(now_ms)
    {
        return Ok(cached.clone());
    }

    for candidate_url in [v2_url, v1_fallback_url] {
        let fetch_res = tokio::time::timeout(
            Duration::from_secs(20),
            client
                .get(candidate_url)
                .header(reqwest::header::USER_AGENT, "fabushi-gateway/2.0")
                .send(),
        )
        .await;
        if let Ok(Ok(resp)) = fetch_res
            && resp.status().is_success()
            && let Ok(body) = resp.text().await
            && let Ok(catalog) = parse_models_dev_v2_json(&body, now_ms)
            && !catalog.providers.is_empty()
        {
            if let Some(p) = cache_path {
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Ok(serialized) = serde_json::to_string(&catalog) {
                    let _ = std::fs::write(p, serialized);
                }
            }
            return Ok(catalog);
        }
    }

    if let Some(cached) = stale_cache {
        return Ok(cached);
    }
    Ok(bundled_offline_models_v2_catalog())
}
