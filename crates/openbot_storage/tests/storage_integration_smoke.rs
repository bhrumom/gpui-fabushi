//! Lean CI compatibility smoke test for `openbot_storage` (Wave 2 hollowed).

use openbot_storage::{AgentMemoryStore, OpenBotDatabase};

#[test]
fn openbot_storage_smoke() {
    let dir = std::env::temp_dir().join(format!(
        "fabushi_openbot_storage_smoke_{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).expect("create dir");
    let db = OpenBotDatabase::open(dir.join("openbot.db")).expect("open db");
    let roster = db.agent_roster();
    assert!(roster.list_agents().expect("list").is_empty());
    let mem = AgentMemoryStore::new(db.clone());
    assert!(mem.list("missing-agent").expect("list mem").is_empty());
    assert!(db.mcp_server_store().list().expect("list mcp").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
