//! Minimal example showing how to build a third-party Fabushi `.fapp` Mini-App in Rust.

use std::collections::BTreeMap;

use fabushi_app_sdk::prelude::*;
use serde_json::{Value, json};

#[derive(Default)]
struct MeritCounterApp {
    chants: u64,
    last_sutra: String,
}

impl FabushiWasmApp for MeritCounterApp {
    fn app_id(&self) -> &'static str {
        "com.example.merit-counter"
    }

    fn list_tools(&self) -> Vec<WasmToolDescriptor> {
        vec![WasmToolDescriptor {
            name: "record_chant".to_string(),
            description: "Increment offline chant counter for a chosen sutra".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sutra": { "type": "string" },
                    "count": { "type": "integer", "minimum": 1 }
                }
            }),
        }]
    }

    fn handle_tool(&mut self, call: WasmToolCall) -> Result<Value, String> {
        match call.tool.as_str() {
            "record_chant" => {
                let sutra = call
                    .args
                    .get("sutra")
                    .and_then(|v| v.as_str())
                    .unwrap_or("心经");
                let delta = call
                    .args
                    .get("count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1);
                self.chants += delta;
                self.last_sutra = sutra.to_string();
                Ok(json!({
                    "sutra": self.last_sutra,
                    "totalChants": self.chants
                }))
            }
            other => Err(format!("unknown tool '{other}'")),
        }
    }

    fn handle_slash(&mut self, call: WasmSlashCall) -> Result<Value, String> {
        if call.command.trim_start_matches('/') == "chant" {
            let count = call.args.trim().parse::<u64>().unwrap_or(1);
            return self.handle_tool(WasmToolCall {
                tool: "record_chant".to_string(),
                args: json!({ "sutra": "心经", "count": count }),
            });
        }
        Err(format!("unsupported command '{}'", call.command))
    }

    fn render_ui(&self, _surface: &str) -> UiSchema {
        UiSchemaBuilder::new("Offline Merit Counter")
            .subtitle("Powered by fabushi_app_sdk")
            .metric_card(
                "total",
                "Total Chants",
                format!("{} 遍", self.chants),
                Some("Saved locally via storage.sync"),
            )
            .main_button("Chant +1", "record_chant")
            .build()
    }
}

fn main() {
    let manifest = ManifestBuilder::new(
        "com.example.merit-counter",
        "merit-counter",
        "Merit Counter",
        "1.0.0",
    )
    .description("Minimal offline-first Fabushi Mini-App example")
    .author("Example Developer", Some("https://example.com"))
    .trust_tier(TrustTier::LocalDev)
    .require_capability("storage.local")
    .require_capability("ai.tools")
    .optional_capability("storage.sync")
    .slash_command(SlashCommandItem {
        command: "/chant".to_string(),
        description: "Add chants offline".to_string(),
        args_hint: Some("[count]".to_string()),
        handler: "slash:chant".to_string(),
    })
    .build_validated()
    .expect("valid manifest");

    let mut router = WasmAppRouter::new(MeritCounterApp::default());
    let slash_out = router.dispatch_slash_json(r#"{"command":"/chant","args":"108"}"#);
    let ui_schema = router.app().render_ui("message_card");

    let mut rpc = HostRpcBuilder::new(&manifest.id);
    let mut items = BTreeMap::new();
    items.insert("chants".to_string(), router.app().chants.to_string());
    let sync_req = rpc.storage_sync_set(items);
    let card_req = rpc.chat_send_card(None, &ui_schema, Some("Completed 108 chants"));

    println!("Manifest: {} v{}", manifest.id, manifest.version);
    println!("Slash result: {slash_out}");
    println!("Sync RPC: {}", serde_json::to_string(&sync_req).unwrap());
    println!("Card RPC: {}", serde_json::to_string(&card_req).unwrap());
}
