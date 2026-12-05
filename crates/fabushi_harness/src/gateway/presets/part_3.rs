use super::*;

pub(super) fn build_presets_tail() -> Vec<MagpiePreset> {
    vec![
        PresetBuilder::new(
            "longcat",
            "LongCat",
            "longcat",
            PresetKind::Vendor,
            "LongCat-Flash-Chat",
        )
        .chat("https://api.longcat.chat/openai/v1")
        .responses("https://api.longcat.chat/openai/v1")
        .anthropic("https://api.longcat.chat/anthropic")
        .models(&["LongCat-Flash-Chat", "LongCat-Flash-Thinking"])
        .links(
            "https://longcat.chat/platform/docs/zh/api-docs",
            "https://longcat.chat/platform/api_keys",
        )
        .catalog("longcat")
        .build(),
        PresetBuilder::new(
            "anthropic",
            "Anthropic Claude",
            "claude-color",
            PresetKind::Vendor,
            "claude-sonnet-4-20250514",
        )
        .short("Anthropic")
        .anthropic("https://api.anthropic.com/v1")
        .default_proto(ProtocolKind::AnthropicMessages)
        .models(&[
            "claude-sonnet-4-20250514",
            "claude-opus-4-20250514",
            "claude-3-7-sonnet-latest",
        ])
        .headers(&["anthropic-workspace-id"])
        .links(
            "https://console.anthropic.com",
            "https://console.anthropic.com/settings/keys",
        )
        .catalog("anthropic")
        .envs(&["ANTHROPIC_API_KEY"])
        .build(),
        PresetBuilder::new("openai", "OpenAI", "openai", PresetKind::Vendor, "gpt-4o")
            .chat("https://api.openai.com/v1")
            .responses("https://api.openai.com/v1")
            .models(&["gpt-4o", "gpt-4.1", "o3-mini", "codex-mini-latest"])
            .links(
                "https://platform.openai.com",
                "https://platform.openai.com/api-keys",
            )
            .catalog("openai")
            .envs(&["OPENAI_API_KEY"])
            .build(),
        PresetBuilder::new(
            "google",
            "Google Gemini",
            "gemini-color",
            PresetKind::Vendor,
            "gemini-2.5-flash",
        )
        .gemini("https://generativelanguage.googleapis.com/v1beta")
        .chat("https://generativelanguage.googleapis.com/v1beta/openai")
        .default_proto(ProtocolKind::GeminiGenerateContent)
        .models(&[
            "gemini-2.5-flash",
            "gemini-2.5-pro",
            "gemini-3.1-pro-preview",
        ])
        .note("Gemini Developer API")
        .links(
            "https://aistudio.google.com",
            "https://aistudio.google.com/apikey",
        )
        .catalog("google")
        .envs(&["GEMINI_API_KEY", "GOOGLE_API_KEY"])
        .build(),
        PresetBuilder::new(
            "google-vertex",
            "Google Vertex AI",
            "vertexai-color",
            PresetKind::Vendor,
            "gemini-2.5-flash",
        )
        .short("Vertex AI")
        .gemini("https://aiplatform.googleapis.com/v1")
        .chat("https://aiplatform.googleapis.com/v1beta1")
        .default_proto(ProtocolKind::GeminiGenerateContent)
        .models(&[
            "gemini-2.5-flash",
            "gemini-2.5-pro",
            "gemini-1.5-pro",
            "gemini-1.5-flash",
            "gemini-3.1-pro-preview",
        ])
        .note("Vertex AI Model Garden & ADC")
        .headers(&["x-goog-user-project"])
        .links(
            "https://cloud.google.com/vertex-ai",
            "https://console.cloud.google.com/vertex-ai",
        )
        .catalog("google-vertex")
        .envs(&[
            "GOOGLE_APPLICATION_CREDENTIALS",
            "CLOUDSDK_CORE_PROJECT",
            "VERTEX_PROJECT_ID",
        ])
        .regions(vec![
            PresetRegion {
                id: "us-central1".to_string(),
                name: "us-central1 (Iowa)".to_string(),
                chat_url: Some("https://us-central1-aiplatform.googleapis.com/v1beta1".to_string()),
                responses_url: None,
                anthropic_url: None,
                gemini_url: Some("https://us-central1-aiplatform.googleapis.com/v1".to_string()),
                keys_url: None,
                website: None,
                models: vec![
                    "gemini-2.5-flash".to_string(),
                    "gemini-2.5-pro".to_string(),
                    "gemini-1.5-pro".to_string(),
                ],
            },
            PresetRegion {
                id: "global".to_string(),
                name: "Global (Auto)".to_string(),
                chat_url: Some("https://aiplatform.googleapis.com/v1beta1".to_string()),
                responses_url: None,
                anthropic_url: None,
                gemini_url: Some("https://aiplatform.googleapis.com/v1".to_string()),
                keys_url: None,
                website: None,
                models: vec![
                    "gemini-2.5-flash".to_string(),
                    "gemini-2.5-pro".to_string(),
                    "gemini-1.5-pro".to_string(),
                ],
            },
        ])
        .build(),
        PresetBuilder::new("xai", "xAI Grok", "xai", PresetKind::Vendor, "grok-3-beta")
            .short("xAI")
            .chat("https://api.x.ai/v1")
            .responses("https://api.x.ai/v1")
            .anthropic("https://api.x.ai")
            .models(&["grok-3-beta", "grok-3-mini-beta"])
            .links("https://console.x.ai", "https://console.x.ai")
            .catalog("xai")
            .envs(&["XAI_API_KEY"])
            .build(),
        PresetBuilder::new(
            "mistral",
            "Mistral AI",
            "mistral-color",
            PresetKind::Vendor,
            "mistral-large-latest",
        )
        .short("Mistral")
        .chat("https://api.mistral.ai/v1")
        .models(&["mistral-large-latest", "codestral-latest"])
        .links(
            "https://console.mistral.ai",
            "https://console.mistral.ai/api-keys",
        )
        .catalog("mistral")
        .envs(&["MISTRAL_API_KEY"])
        .build(),
        PresetBuilder::new(
            "groq",
            "Groq",
            "groq",
            PresetKind::Vendor,
            "llama-3.3-70b-versatile",
        )
        .chat("https://api.groq.com/openai/v1")
        .responses("https://api.groq.com/openai/v1")
        .models(&["llama-3.3-70b-versatile", "deepseek-r1-distill-llama-70b"])
        .links("https://console.groq.com", "https://console.groq.com/keys")
        .catalog("groq")
        .envs(&["GROQ_API_KEY"])
        .build(),
        PresetBuilder::new(
            "nous",
            "Nous Portal",
            "nousresearch",
            PresetKind::Vendor,
            "Hermes-3-Llama-3.1-70B",
        )
        .chat("https://inference-api.nousresearch.com/v1")
        .models(&["Hermes-3-Llama-3.1-70B", "DeepHermes-3-Llama-3-8B-Preview"])
        .note("Nous Research · Hermes models")
        .links(
            "https://portal.nousresearch.com",
            "https://portal.nousresearch.com",
        )
        .envs(&["NOUS_API_KEY"])
        .build(),
        // --- Relays ---
        PresetBuilder::new(
            "openrouter",
            "OpenRouter",
            "openrouter",
            PresetKind::Relay,
            "anthropic/claude-sonnet-4",
        )
        .chat("https://openrouter.ai/api/v1")
        .anthropic("https://openrouter.ai/api")
        .models(&[
            "anthropic/claude-sonnet-4",
            "openai/gpt-4o",
            "deepseek/deepseek-chat-v3-0324",
        ])
        .headers(&["HTTP-Referer", "X-OpenRouter-Title"])
        .links("https://openrouter.ai", "https://openrouter.ai/keys")
        .catalog("openrouter")
        .envs(&["OPENROUTER_API_KEY"])
        .build(),
        PresetBuilder::new(
            "siliconflow",
            "SiliconFlow (硅基流动)",
            "siliconcloud-color",
            PresetKind::Relay,
            "deepseek-ai/DeepSeek-V3",
        )
        .short("SiliconFlow")
        .chat("https://api.siliconflow.cn/v1")
        .models(&[
            "deepseek-ai/DeepSeek-V3",
            "deepseek-ai/DeepSeek-R1",
            "Qwen/Qwen2.5-72B-Instruct",
        ])
        .key_plans()
        .regions(vec![
            region(
                "cn",
                "China",
                Some("https://api.siliconflow.cn/v1"),
                None,
                None,
            ),
            region(
                "intl",
                "Global",
                Some("https://api.siliconflow.com/v1"),
                None,
                None,
            ),
        ])
        .links(
            "https://cloud.siliconflow.cn",
            "https://cloud.siliconflow.cn/account/ak",
        )
        .catalog("siliconflow")
        .envs(&["SILICONFLOW_API_KEY"])
        .build(),
        PresetBuilder::new(
            "vercel",
            "Vercel AI Gateway",
            "vercel",
            PresetKind::Relay,
            "anthropic/claude-sonnet-4",
        )
        .short("Vercel")
        .chat("https://ai-gateway.vercel.sh/v1")
        .responses("https://ai-gateway.vercel.sh/v1")
        .anthropic("https://ai-gateway.vercel.sh")
        .models(&["anthropic/claude-sonnet-4", "openai/gpt-4o"])
        .links(
            "https://vercel.com/docs/ai-gateway",
            "https://vercel.com/d?to=%2F%5Bteam%5D%2F%7E%2Fai-gateway%2Fapi-keys",
        )
        .catalog("vercel")
        .build(),
        PresetBuilder::new(
            "together",
            "Together AI",
            "together-color",
            PresetKind::Relay,
            "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        )
        .chat("https://api.together.xyz/v1")
        .models(&[
            "meta-llama/Llama-3.3-70B-Instruct-Turbo",
            "deepseek-ai/DeepSeek-V3",
        ])
        .links(
            "https://api.together.ai",
            "https://api.together.ai/settings/api-keys",
        )
        .catalog("togetherai")
        .envs(&["TOGETHER_API_KEY"])
        .build(),
        PresetBuilder::new(
            "fireworks",
            "Fireworks AI",
            "fireworks-color",
            PresetKind::Relay,
            "accounts/fireworks/models/deepseek-v3",
        )
        .short("Fireworks")
        .chat("https://api.fireworks.ai/inference/v1")
        .models(&[
            "accounts/fireworks/models/deepseek-v3",
            "accounts/fireworks/models/llama-v3p3-70b-instruct",
        ])
        .links(
            "https://fireworks.ai",
            "https://app.fireworks.ai/settings/users/api-keys",
        )
        .catalog("fireworks-ai")
        .envs(&["FIREWORKS_API_KEY"])
        .build(),
        PresetBuilder::new(
            "fireworks-nexus",
            "Fireworks Nexus",
            "fireworks-color",
            PresetKind::Relay,
            "auto",
        )
        .short("Nexus")
        .chat("https://api.fireworks.ai/inference/v1")
        .responses("https://api.fireworks.ai/inference/v1")
        .anthropic("https://api.fireworks.ai/inference")
        .models(&["auto"])
        .headers(&["x-anthropic-api-key", "x-openai-api-key"])
        .note("Nexus Auto · Pro, Team, Enterprise")
        .links(
            "https://docs.fireworks.ai/nexus",
            "https://nexus.fireworks.ai/settings/api-keys",
        )
        .build(),
        PresetBuilder::new(
            "nvidia",
            "NVIDIA NIM",
            "nvidia-color",
            PresetKind::Relay,
            "meta/llama-3.3-70b-instruct",
        )
        .chat("https://integrate.api.nvidia.com/v1")
        .models(&["meta/llama-3.3-70b-instruct", "deepseek-ai/deepseek-r1"])
        .links(
            "https://build.nvidia.com",
            "https://build.nvidia.com/settings/api-keys",
        )
        .catalog("nvidia")
        .envs(&["NVIDIA_API_KEY"])
        .build(),
        PresetBuilder::new(
            "modelscope",
            "ModelScope (魔搭)",
            "modelscope-color",
            PresetKind::Relay,
            "Qwen/Qwen2.5-Coder-32B-Instruct",
        )
        .short("ModelScope")
        .chat("https://api-inference.modelscope.cn/v1")
        .responses("https://api-inference.modelscope.cn/v1")
        .models(&["Qwen/Qwen2.5-Coder-32B-Instruct", "deepseek-ai/DeepSeek-V3"])
        .note("魔搭 · API-Inference")
        .links(
            "https://modelscope.cn/docs/model-service/API-Inference/intro",
            "https://modelscope.cn/my/myaccesstoken",
        )
        .catalog("modelscope")
        .envs(&["MODELSCOPE_API_KEY"])
        .build(),
        PresetBuilder::new(
            "opencode-zen",
            "OpenCode Zen",
            "opencode",
            PresetKind::Relay,
            "big-pickle",
        )
        .chat("https://opencode.ai/zen/v1")
        .responses("https://opencode.ai/zen/v1")
        .anthropic("https://opencode.ai/zen")
        .models(&["big-pickle", "glm-5-free"])
        .no_key(Some("optional: free models need no key"))
        .note("free coding models with optional key")
        .links("https://opencode.ai/docs/zen", "https://opencode.ai/auth")
        .catalog("opencode")
        .build(),
        PresetBuilder::new(
            "kilo",
            "Kilo Gateway",
            "kilo",
            PresetKind::Relay,
            "kilo/auto:free",
        )
        .chat("https://api.kilo.ai/api/openrouter")
        .models(&["kilo/auto:free"])
        .no_key(Some("optional: free models need no key"))
        .note("free models with no key")
        .links("https://kilo.ai/docs/gateway", "https://app.kilo.ai")
        .build(),
        PresetBuilder::new(
            "aihubmix",
            "AiHubMix",
            "aihubmix-color",
            PresetKind::Relay,
            "gpt-4o",
        )
        .chat("https://aihubmix.com/v1")
        .anthropic("https://aihubmix.com")
        .models(&["gpt-4o", "claude-sonnet-4-20250514", "deepseek-chat"])
        .links("https://aihubmix.com", "https://console.aihubmix.com/token")
        .build(),
        PresetBuilder::new(
            "302ai",
            "302.AI",
            "ai302-color",
            PresetKind::Relay,
            "gpt-4o",
        )
        .chat("https://api.302.ai/v1")
        .anthropic("https://api.302.ai")
        .models(&["gpt-4o", "claude-sonnet-4-20250514", "deepseek-chat"])
        .links("https://302.ai", "https://302.ai/api-keys/list")
        .build(),
        PresetBuilder::new(
            "aigocode",
            "AIGoCode",
            "aigocode",
            PresetKind::Relay,
            "claude-sonnet-4-20250514",
        )
        .chat("https://api.aigocode.dev/v1")
        .responses("https://api.aigocode.dev/v1")
        .anthropic("https://api.aigocode.dev")
        .models(&["claude-sonnet-4-20250514", "gpt-4o"])
        .links(
            "https://www.aigocode.net",
            "https://www.aigocode.net/dashboard/keys",
        )
        .build(),
        // --- Local ---
        PresetBuilder::new(
            "ollama",
            "Ollama (Local)",
            "ollama",
            PresetKind::Local,
            "qwen3:8b",
        )
        .short("Ollama")
        .chat("http://127.0.0.1:11434/v1")
        .anthropic("http://127.0.0.1:11434")
        .models(&["qwen3:8b", "llama3.2", "deepseek-r1:8b"])
        .no_key(Some("No API key required for local Ollama"))
        .note("your local models (127.0.0.1:11434)")
        .links("https://ollama.com", "")
        .build(),
        PresetBuilder::new(
            "lmstudio",
            "LM Studio",
            "lmstudio",
            PresetKind::Local,
            "local-model",
        )
        .chat("http://127.0.0.1:1234/v1")
        .models(&["local-model"])
        .no_key(Some("No API key required for local LM Studio"))
        .note("local server, port 1234 by default")
        .links("https://lmstudio.ai", "")
        .build(),
        PresetBuilder::new(
            "omlx",
            "oMLX",
            "omlx",
            PresetKind::Local,
            "mlx-community/Qwen3-8B-4bit",
        )
        .chat("http://127.0.0.1:8000/v1")
        .responses("http://127.0.0.1:8000/v1")
        .anthropic("http://127.0.0.1:8000")
        .models(&["mlx-community/Qwen3-8B-4bit"])
        .no_key(Some("No API key required for local oMLX"))
        .note("local server, port 8000 by default")
        .links("https://omlx.ai", "")
        .build(),
        PresetBuilder::new(
            "mlx-serve",
            "MLX-Serve",
            "mlx-serve",
            PresetKind::Local,
            "mlx-default",
        )
        .chat("http://127.0.0.1:8080/v1")
        .responses("http://127.0.0.1:8080/v1")
        .anthropic("http://127.0.0.1:8080")
        .models(&["mlx-default"])
        .no_key(Some("No API key required for local MLX-Serve"))
        .note("local server, port 8080 by default")
        .links("https://github.com/ddalcu/mlx-serve", "")
        .build(),
        PresetBuilder::new(
            "gpustack",
            "GPUStack",
            "gpustack",
            PresetKind::Local,
            "qwen3-8b",
        )
        .chat("http://127.0.0.1/v1")
        .models(&["qwen3-8b"])
        .no_key(Some("Optional API key for local GPUStack"))
        .note("self-hosted GPU cluster server")
        .links("https://github.com/gpustack/gpustack", "")
        .build(),
        // --- Remote & Custom ---
        PresetBuilder::new(
            "remote-magpie",
            "Remote Magpie Gateway",
            "magpie",
            PresetKind::Remote,
            "auto/gemini-3.8-flash",
        )
        .short("Remote Magpie")
        .chat("http://127.0.0.1:3425/v1")
        .responses("http://127.0.0.1:3425/backend-api/codex")
        .anthropic("http://127.0.0.1:3425")
        .models(&["auto/gemini-3.8-flash", "auto/gemini-3.1-pro-preview"])
        .no_key(Some("Optional gateway access key"))
        .note("another computer's Magpie gateway (default 127.0.0.1:3425)")
        .links("https://github.com/yetone/magpie", "")
        .build(),
        PresetBuilder::new(
            "custom-openai",
            "Custom OpenAI-Compatible",
            "openai",
            PresetKind::Custom,
            "gpt-4o",
        )
        .chat("https://api.example.com/v1")
        .models(&["gpt-4o"])
        .note("OpenAI Chat Completions (/chat/completions)")
        .build(),
        PresetBuilder::new(
            "custom-anthropic",
            "Custom Anthropic-Compatible",
            "claude-color",
            PresetKind::Custom,
            "claude-sonnet-4-20250514",
        )
        .anthropic("https://api.example.com")
        .default_proto(ProtocolKind::AnthropicMessages)
        .models(&["claude-sonnet-4-20250514"])
        .note("Anthropic Messages (/v1/messages)")
        .build(),
        PresetBuilder::new(
            "custom-gemini",
            "Custom Gemini-Compatible",
            "gemini-color",
            PresetKind::Custom,
            "gemini-2.5-flash",
        )
        .gemini("https://generativelanguage.googleapis.com/v1beta")
        .default_proto(ProtocolKind::GeminiGenerateContent)
        .models(&["gemini-2.5-flash"])
        .note("Google Gemini API (:generateContent)")
        .build(),
        PresetBuilder::new(
            "custom-responses",
            "Custom Codex Responses",
            "openai",
            PresetKind::Custom,
            "codex-mini-latest",
        )
        .responses("https://api.example.com/v1")
        .default_proto(ProtocolKind::CodexResponses)
        .models(&["codex-mini-latest"])
        .note("OpenAI Responses API (/responses)")
        .build(),
    ]
}
