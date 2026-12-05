use super::*;

pub(super) fn build_presets() -> Vec<MagpiePreset> {
    let ark_models = &[
        "ark-code-latest",
        "doubao-seed-evolving",
        "doubao-seed-2.1-pro",
        "doubao-seed-2.1-lite",
        "minimax-m3",
        "glm-5.3",
        "deepseek-v4.1-flash",
        "deepseek-v4-pro",
        "kimi-k3",
    ];
    let alibaba_plan_models = &[
        "auto",
        "qwen3.8-max",
        "qwen3.8-flash",
        "qwen3.7-max",
        "qwen3.7-plus",
        "deepseek-v4.1-flash",
        "deepseek-v4-pro",
        "glm-5.3",
    ];

    let mut out = vec![
        // --- Vendors ---
        PresetBuilder::new(
            "deepseek",
            "DeepSeek",
            "deepseek-color",
            PresetKind::Vendor,
            "deepseek-chat",
        )
        .chat("https://api.deepseek.com/v1")
        .responses("https://api.deepseek.com/v1")
        .anthropic("https://api.deepseek.com/anthropic")
        .models(&["deepseek-chat", "deepseek-reasoner"])
        .links(
            "https://platform.deepseek.com",
            "https://platform.deepseek.com/api_keys",
        )
        .catalog("deepseek")
        .envs(&["DEEPSEEK_API_KEY"])
        .build(),
        PresetBuilder::new(
            "moonshot",
            "Kimi (Moonshot Global)",
            "kimi",
            PresetKind::Vendor,
            "kimi-k2.5",
        )
        .short("Kimi")
        .chat("https://api.moonshot.ai/v1")
        .anthropic("https://api.moonshot.ai/anthropic")
        .models(&["kimi-k2.5", "kimi-k2-0905-preview", "moonshot-v1-128k"])
        .links(
            "https://platform.kimi.ai?aff=magpie",
            "https://platform.kimi.ai/console/api-keys?aff=magpie",
        )
        .catalog("moonshotai")
        .envs(&["MOONSHOT_API_KEY", "KIMI_API_KEY"])
        .build(),
        PresetBuilder::new(
            "moonshot-cn",
            "Kimi (China)",
            "kimi",
            PresetKind::Vendor,
            "kimi-k2.5",
        )
        .short("Kimi CN")
        .chat("https://api.moonshot.cn/v1")
        .anthropic("https://api.moonshot.cn/anthropic")
        .models(&["kimi-k2.5", "kimi-k2-0905-preview", "moonshot-v1-128k"])
        .links(
            "https://platform.kimi.com?aff=magpie",
            "https://platform.kimi.com/console/api-keys?aff=magpie",
        )
        .catalog("moonshotai")
        .envs(&["MOONSHOT_API_KEY", "KIMI_API_KEY"])
        .build(),
        PresetBuilder::new(
            "kimi-code",
            "Kimi Code",
            "kimi",
            PresetKind::Vendor,
            "kimi-for-coding",
        )
        .chat("https://api.kimi.ai/coding/v1")
        .anthropic("https://api.kimi.ai/coding")
        .models(&["kimi-for-coding", "k3"])
        .split_accounts()
        .note("Membership")
        .links(
            "https://www.kimi.ai/code?aff=magpie",
            "https://www.kimi.ai/code/console?aff=magpie",
        )
        .catalog("kimi-code-plan-global")
        .build(),
        PresetBuilder::new(
            "kimi-code-cn",
            "Kimi Code (China)",
            "kimi",
            PresetKind::Vendor,
            "kimi-for-coding",
        )
        .short("Kimi Code CN")
        .chat("https://api.kimi.com/coding/v1")
        .anthropic("https://api.kimi.com/coding")
        .models(&["kimi-for-coding", "k3"])
        .split_accounts()
        .note("Membership · China")
        .links(
            "https://www.kimi.com/code?aff=magpie",
            "https://www.kimi.com/code/console?aff=magpie",
        )
        .catalog("kimi-code-plan-cn")
        .build(),
        PresetBuilder::new(
            "zhipu",
            "Zhipu GLM (智谱清言)",
            "zhipu-color",
            PresetKind::Vendor,
            "glm-5",
        )
        .short("Zhipu GLM")
        .chat("https://open.bigmodel.cn/api/paas/v4")
        .responses("https://open.bigmodel.cn/api/v1")
        .anthropic("https://open.bigmodel.cn/api/anthropic")
        .models(&["glm-5", "glm-4.7", "glm-4.5-air", "glm-4-plus"])
        .region_label("Plan")
        .key_plans()
        .regions(vec![
            region(
                "api",
                "Pay as you go",
                Some("https://open.bigmodel.cn/api/paas/v4"),
                None,
                Some("https://open.bigmodel.cn/api/anthropic"),
            ),
            region(
                "coding",
                "Coding Plan",
                Some("https://open.bigmodel.cn/api/coding/paas/v4"),
                Some("https://open.bigmodel.cn/api/v1"),
                Some("https://open.bigmodel.cn/api/anthropic"),
            ),
        ])
        .links(
            "https://open.bigmodel.cn",
            "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys",
        )
        .catalog("zhipuai")
        .envs(&["ZHIPU_API_KEY", "ZHIPUAI_API_KEY"])
        .build(),
        PresetBuilder::new("zai", "Z.ai", "zai", PresetKind::Vendor, "glm-5")
            .chat("https://api.z.ai/api/paas/v4")
            .responses("https://api.z.ai/api/v1")
            .anthropic("https://api.z.ai/api/anthropic")
            .models(&["glm-5", "glm-4.7"])
            .region_label("Plan")
            .key_plans()
            .regions(vec![
                region(
                    "api",
                    "Pay as you go",
                    Some("https://api.z.ai/api/paas/v4"),
                    None,
                    Some("https://api.z.ai/api/anthropic"),
                ),
                region(
                    "coding",
                    "Coding Plan",
                    Some("https://api.z.ai/api/coding/paas/v4"),
                    Some("https://api.z.ai/api/v1"),
                    Some("https://api.z.ai/api/anthropic"),
                ),
            ])
            .links("https://z.ai", "https://z.ai/manage-apikey/apikey-list")
            .catalog("zhipuai")
            .build(),
        PresetBuilder::new(
            "minimax",
            "MiniMax",
            "minimax-color",
            PresetKind::Vendor,
            "MiniMax-M2.5",
        )
        .chat("https://api.minimax.io/v1")
        .anthropic("https://api.minimax.io/anthropic")
        .models(&["MiniMax-M2.5", "MiniMax-Text-01"])
        .links(
            "https://platform.minimax.io",
            "https://platform.minimax.io/user-center/basic-information/interface-key",
        )
        .catalog("minimax")
        .envs(&["MINIMAX_API_KEY"])
        .build(),
        PresetBuilder::new(
            "minimax-cn",
            "MiniMax (China)",
            "minimax-color",
            PresetKind::Vendor,
            "MiniMax-M2.5",
        )
        .short("MiniMax CN")
        .chat("https://api.minimaxi.com/v1")
        .anthropic("https://api.minimaxi.com/anthropic")
        .models(&["MiniMax-M2.5", "MiniMax-Text-01"])
        .links(
            "https://platform.minimaxi.com",
            "https://platform.minimaxi.com/user-center/basic-information/interface-key",
        )
        .catalog("minimax")
        .envs(&["MINIMAX_API_KEY"])
        .build(),
        PresetBuilder::new(
            "stepfun",
            "StepFun",
            "stepfun",
            PresetKind::Vendor,
            "step-3",
        )
        .chat("https://api.stepfun.ai/step_plan/v1")
        .anthropic("https://api.stepfun.ai/step_plan")
        .models(&["step-3", "step-2-16k"])
        .region_label("Plan")
        .key_plans()
        .regions(vec![
            region(
                "plan",
                "Step Plan",
                Some("https://api.stepfun.ai/step_plan/v1"),
                None,
                Some("https://api.stepfun.ai/step_plan"),
            ),
            region(
                "api",
                "Pay as you go",
                Some("https://api.stepfun.ai/v1"),
                None,
                Some("https://api.stepfun.ai"),
            ),
        ])
        .links(
            "https://platform.stepfun.ai",
            "https://platform.stepfun.ai/interface-key",
        )
        .catalog("stepfun-ai-step-plan, stepfun-ai")
        .envs(&["STEPFUN_API_KEY"])
        .build(),
        PresetBuilder::new(
            "stepfun-cn",
            "StepFun (China)",
            "stepfun",
            PresetKind::Vendor,
            "step-3",
        )
        .short("StepFun CN")
        .chat("https://api.stepfun.com/step_plan/v1")
        .anthropic("https://api.stepfun.com/step_plan")
        .models(&["step-3", "step-2-16k"])
        .region_label("Plan")
        .key_plans()
        .regions(vec![
            region(
                "plan",
                "Step Plan",
                Some("https://api.stepfun.com/step_plan/v1"),
                None,
                Some("https://api.stepfun.com/step_plan"),
            ),
            region(
                "api",
                "Pay as you go",
                Some("https://api.stepfun.com/v1"),
                None,
                Some("https://api.stepfun.com"),
            ),
        ])
        .links(
            "https://platform.stepfun.com",
            "https://platform.stepfun.com/interface-key",
        )
        .catalog("stepfun-step-plan, stepfun")
        .envs(&["STEPFUN_API_KEY"])
        .build(),
        PresetBuilder::new(
            "xiaomi",
            "Xiaomi MiMo",
            "mimocode",
            PresetKind::Vendor,
            "mimo-v2.6-pro",
        )
        .chat("https://token-plan-cn.xiaomimimo.com/v1")
        .responses("https://token-plan-cn.xiaomimimo.com/v1")
        .anthropic("https://token-plan-cn.xiaomimimo.com/anthropic")
        .models(&["mimo-v2.6-pro", "mimo-v2.6-flash"])
        .key_plans()
        .note("Token Plan · pay as you go")
        .regions(vec![
            region(
                "plan-cn",
                "Plan · China",
                Some("https://token-plan-cn.xiaomimimo.com/v1"),
                Some("https://token-plan-cn.xiaomimimo.com/v1"),
                Some("https://token-plan-cn.xiaomimimo.com/anthropic"),
            ),
            region(
                "plan-sgp",
                "Plan · Singapore",
                Some("https://token-plan-sgp.xiaomimimo.com/v1"),
                Some("https://token-plan-sgp.xiaomimimo.com/v1"),
                Some("https://token-plan-sgp.xiaomimimo.com/anthropic"),
            ),
            region(
                "plan-ams",
                "Plan · Europe",
                Some("https://token-plan-ams.xiaomimimo.com/v1"),
                Some("https://token-plan-ams.xiaomimimo.com/v1"),
                Some("https://token-plan-ams.xiaomimimo.com/anthropic"),
            ),
            region(
                "api",
                "Pay as you go",
                Some("https://api.xiaomimimo.com/v1"),
                Some("https://api.xiaomimimo.com/v1"),
                Some("https://api.xiaomimimo.com/anthropic"),
            ),
        ])
        .links(
            "https://platform.xiaomimimo.com",
            "https://platform.xiaomimimo.com/token-plan",
        )
        .catalog("xiaomi")
        .build(),
        PresetBuilder::new(
            "qwen",
            "Qwen (DashScope Intl)",
            "qwen-color",
            PresetKind::Vendor,
            "qwen-plus",
        )
        .short("Qwen")
        .chat("https://dashscope-intl.aliyuncs.com/compatible-mode/v1")
        .anthropic("https://dashscope-intl.aliyuncs.com/apps/anthropic")
        .models(&["qwen-plus", "qwen3-max", "qwen3-coder-plus", "qwen-turbo"])
        .note("DashScope · intl")
        .links(
            "https://modelstudio.console.alibabacloud.com",
            "https://modelstudio.console.alibabacloud.com/?tab=playground#/api-key",
        )
        .catalog("alibaba")
        .envs(&["DASHSCOPE_API_KEY", "QWEN_API_KEY"])
        .build(),
        PresetBuilder::new(
            "qwen-cn",
            "Qwen (China)",
            "qwen-color",
            PresetKind::Vendor,
            "qwen-plus",
        )
        .short("Qwen CN")
        .chat("https://dashscope.aliyuncs.com/compatible-mode/v1")
        .anthropic("https://dashscope.aliyuncs.com/apps/anthropic")
        .models(&["qwen-plus", "qwen3-max", "qwen3-coder-plus", "qwen-turbo"])
        .note("DashScope · China")
        .links(
            "https://bailian.console.aliyun.com",
            "https://bailian.console.aliyun.com/?tab=model#/api-key",
        )
        .catalog("alibaba")
        .envs(&["DASHSCOPE_API_KEY", "QWEN_API_KEY"])
        .build(),
        PresetBuilder::new(
            "qwen-token-plan",
            "Qwen Token Plan",
            "qwen-color",
            PresetKind::Vendor,
            "auto",
        )
        .short("Qwen Plan")
        .chat("https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1")
        .anthropic("https://token-plan.maas.qianwenaiapi.com/apps/anthropic")
        .models(alibaba_plan_models)
        .note("Qwen AI platform · subscription")
        .links(
            "https://platform.qianwenai.com/docs/token-plan/overview",
            "https://platform.qianwenai.com/home/analytics/token-plan/individual",
        )
        .build(),
        PresetBuilder::new(
            "bailian-token-plan",
            "Bailian Token Plan",
            "bailian-color",
            PresetKind::Vendor,
            "auto",
        )
        .short("Bailian Plan")
        .chat("https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1")
        .anthropic("https://token-plan.cn-beijing.maas.aliyuncs.com/apps/anthropic")
        .models(alibaba_plan_models)
        .note("Alibaba Cloud Bailian · subscription")
        .links(
            "https://help.aliyun.com/zh/model-studio/token-plan-overview",
            "https://bailian.console.aliyun.com/cn-beijing/subscription/token-plan/personal",
        )
        .build(),
        PresetBuilder::new(
            "baidu-qianfan",
            "Baidu Qianfan",
            "baiducloud-color",
            PresetKind::Vendor,
            "qianfan-code-latest",
        )
        .chat("https://qianfan.baidubce.com/v2/tokenplan/personal")
        .responses("https://qianfan.baidubce.com/v2/tokenplan/personal")
        .anthropic("https://qianfan.baidubce.com/anthropic/tokenplan/personal")
        .models(&[
            "qianfan-code-latest",
            "deepseek-v4.1-flash",
            "deepseek-v4-pro",
            "glm-5.3",
        ])
        .region_label("Plan")
        .key_plans()
        .regions(vec![
            region(
                "personal",
                "Token Plan Personal",
                Some("https://qianfan.baidubce.com/v2/tokenplan/personal"),
                Some("https://qianfan.baidubce.com/v2/tokenplan/personal"),
                Some("https://qianfan.baidubce.com/anthropic/tokenplan/personal"),
            ),
            region(
                "team",
                "Token Plan Enterprise",
                Some("https://qianfan.baidubce.com/v2/tokenplan/team"),
                Some("https://qianfan.baidubce.com/v2/tokenplan/team"),
                Some("https://qianfan.baidubce.com/anthropic/tokenplan/team"),
            ),
            region(
                "api",
                "Pay as you go",
                Some("https://qianfan.baidubce.com/v2"),
                Some("https://qianfan.baidubce.com/v2"),
                Some("https://qianfan.baidubce.com/anthropic"),
            ),
        ])
        .links(
            "https://cloud.baidu.com/doc/qianfan/s/Dmrabu8b6",
            "https://console.bce.baidu.com/qianfan/resource/token-plan",
        )
        .build(),
        PresetBuilder::new(
            "tencent-cloud",
            "Tencent Cloud",
            "tencentcloud-color",
            PresetKind::Vendor,
            "tc-code-latest",
        )
        .chat("https://tokenhub.tencentmaas.com/plan/v3")
        .responses("https://tokenhub.tencentmaas.com/plan/v3")
        .anthropic("https://tokenhub.tencentmaas.com/plan/anthropic")
        .models(&[
            "tc-code-latest",
            "auto",
            "hy4-preview",
            "glm-5.3",
            "kimi-k3",
            "deepseek-v4-pro",
        ])
        .key_plans()
        .regions(vec![
            region(
                "plan",
                "Plan · China",
                Some("https://tokenhub.tencentmaas.com/plan/v3"),
                Some("https://tokenhub.tencentmaas.com/plan/v3"),
                Some("https://tokenhub.tencentmaas.com/plan/anthropic"),
            ),
            region(
                "cn",
                "Pay as you go · China",
                Some("https://tokenhub.tencentmaas.com/v1"),
                Some("https://tokenhub.tencentmaas.com/v1"),
                Some("https://tokenhub.tencentmaas.com"),
            ),
            region(
                "intl",
                "Pay as you go · Global",
                Some("https://tokenhub-intl.tencentmaas.com/v1"),
                Some("https://tokenhub-intl.tencentmaas.com/v1"),
                Some("https://tokenhub-intl.tencentmaas.com"),
            ),
            region(
                "enterprise-intl",
                "Enterprise plan · Global",
                Some("https://tokenhub-intl.tencentmaas.com/plan/v3"),
                Some("https://tokenhub-intl.tencentmaas.com/plan/v3"),
                Some("https://tokenhub-intl.tencentmaas.com/plan/anthropic"),
            ),
        ])
        .links(
            "https://cloud.tencent.com/document/product/1823/130060",
            "https://console.cloud.tencent.com/tokenhub/tokenplan",
        )
        .build(),
        PresetBuilder::new(
            "volcengine",
            "Volcengine Ark (火山方舟)",
            "volcengine-color",
            PresetKind::Vendor,
            "ark-code-latest",
        )
        .short("Volcengine Ark")
        .chat("https://ark.cn-beijing.volces.com/api/coding/v3")
        .responses("https://ark.cn-beijing.volces.com/api/coding/v3")
        .anthropic("https://ark.cn-beijing.volces.com/api/coding")
        .models(ark_models)
        .region_label("Plan")
        .key_plans()
        .regions(vec![
            region(
                "coding",
                "Coding Plan",
                Some("https://ark.cn-beijing.volces.com/api/coding/v3"),
                Some("https://ark.cn-beijing.volces.com/api/coding/v3"),
                Some("https://ark.cn-beijing.volces.com/api/coding"),
            ),
            region(
                "agent",
                "Agent Plan",
                Some("https://ark.cn-beijing.volces.com/api/plan/v3"),
                Some("https://ark.cn-beijing.volces.com/api/plan/v3"),
                Some("https://ark.cn-beijing.volces.com/api/plan"),
            ),
            region(
                "api",
                "Pay as you go",
                Some("https://ark.cn-beijing.volces.com/api/v3"),
                Some("https://ark.cn-beijing.volces.com/api/v3"),
                None,
            ),
        ])
        .note("火山方舟 · Coding / Agent Plan")
        .links(
            "https://www.volcengine.com/docs/82379/1925114",
            "https://ark.volcengine.com/region:cn-beijing/apikey",
        )
        .build(),
    ];
    out.extend(super::part_3::build_presets_tail());
    out
}

pub(super) static PRESETS_CACHE: OnceLock<Vec<MagpiePreset>> = OnceLock::new();

/// Return the canonical list of all built-in Magpie provider presets.
pub fn all_presets() -> &'static [MagpiePreset] {
    PRESETS_CACHE.get_or_init(build_presets).as_slice()
}

/// Resolve legacy or shorthand preset aliases into `(preset_id, optional_region_id)`.
pub fn canonical_preset_alias(id: &str) -> (&str, Option<&str>) {
    match id.trim().to_ascii_lowercase().as_str() {
        "qianfan-token-plan" => ("baidu-qianfan", None),
        "tencent-token-plan" => ("tencent-cloud", Some("plan")),
        "tencent-tokenhub-cn" => ("tencent-cloud", Some("cn")),
        "tencent-tokenhub" => ("tencent-cloud", Some("intl")),
        "magpie-local" | "magpie_local" => ("remote-magpie", None),
        "gemini" => ("google", None),
        "vertex" | "vertex-ai" | "google-vertex" | "vertex_ai" => ("google-vertex", None),
        "vertex-us" | "vertex-central" => ("google-vertex", Some("us-central1")),
        "kimi" => ("moonshot", None),
        "kimi-cn" => ("moonshot-cn", None),
        "glm" => ("zhipu", None),
        _ => (id.trim(), None),
    }
}

pub(super) fn canonical_region_id<'a>(preset_id: &str, region_id: &'a str) -> &'a str {
    if preset_id.eq_ignore_ascii_case("tencent-cloud")
        && region_id.eq_ignore_ascii_case("enterprise")
    {
        return "plan";
    }
    region_id
}

/// Find a preset by ID (case-insensitive) or known alias.
pub fn find_preset(id: &str) -> Option<&'static MagpiePreset> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (canonical, _) = canonical_preset_alias(trimmed);
    all_presets()
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(canonical))
}

/// Resolve preset endpoints applying any alias default region unless `region_id` overrides it.
pub fn resolve_preset_endpoints(
    id: &str,
    region_id: Option<&str>,
    preferred_protocol: Option<ProtocolKind>,
) -> Option<ResolvedPresetEndpoint> {
    let (canonical, alias_region) = canonical_preset_alias(id);
    let preset = all_presets()
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(canonical))?;
    let effective_region = region_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(alias_region);
    preset.resolve_endpoint(effective_region, preferred_protocol)
}
