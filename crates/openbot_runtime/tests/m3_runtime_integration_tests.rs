//! Lean CI compatibility smoke tests for `openbot_runtime` core services (Wave 2 hollowed).

use openbot_runtime::agent_lifecycle::CreateAgentRequest;
use openbot_runtime::skill_mcp_service::{RegisterMcpServerInput, SaveSkillInput};
use openbot_runtime::OpenBotHostRuntime;
use openbot_storage::McpTransport;

#[test]
fn openbot_host_runtime_core_smoke() {
    let dir = std::env::temp_dir().join(format!(
        "fabushi_openbot_m3_smoke_{}",
        uuid::Uuid::new_v4().simple()
    ));
    let rt = OpenBotHostRuntime::open(&dir).expect("open host runtime");
    let agent = rt
        .agents()
        .create_agent_full(CreateAgentRequest {
            name: "SmokeAgent".to_string(),
            ..Default::default()
        })
        .expect("create agent");
    assert_eq!(rt.agents().list_agents().len(), 1);
    assert!(rt.agents().get_agent(&agent.id).is_some());

    let skill = rt
        .skills()
        .save_skill(SaveSkillInput {
            agent_id: agent.id.clone(),
            slug: "smoke-skill".to_string(),
            name: "SmokeSkill".to_string(),
            description: "smoke".to_string(),
            instructions: "be concise".to_string(),
            triggers: Vec::new(),
            tools: Vec::new(),
            origin: None,
            enabled: Some(true),
        })
        .expect("save skill");
    assert_eq!(rt.skills().list_skills(&agent.id).expect("list").len(), 1);
    assert_eq!(skill.skill.name, "SmokeSkill");

    let srv = rt
        .mcp()
        .register_server(RegisterMcpServerInput {
            id: None,
            name: "smoke-mcp".to_string(),
            transport: McpTransport::Http,
            enabled: Some(true),
            command: None,
            args: Vec::new(),
            env: Vec::new(),
            env_passthrough: Vec::new(),
            working_directory: None,
            url: Some("https://example.com/mcp".to_string()),
            headers: Vec::new(),
        })
        .expect("register mcp");
    assert_eq!(srv.name, "smoke-mcp");
    let _ = std::fs::remove_dir_all(&dir);
}
