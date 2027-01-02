use crate::db::schema::ALL_MIGRATIONS;
use fabushi_core::error::{Result, TelegramError};
use rusqlite::Connection;

/// Runs all database schema migrations sequentially and idempotently.
pub fn run_migrations(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS _schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL);
        "#,
    ).map_err(|e| TelegramError::Database(format!("Failed to create _schema_migrations: {}", e)))?;

    let essential_already_expected: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = 1)",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);

    if essential_already_expected {
        const CORE_TABLES: &[&str] = &[
            "users",
            "sessions",
            "chats",
            "chat_members",
            "forum_topics",
            "messages",
            "pts_sequences",
            "pts_updates",
            "message_dedup",
            "read_states",
        ];
        for table in CORE_TABLES {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                    [table],
                    |row| row.get(0),
                )
                .map_err(|e| TelegramError::Database(format!("Schema check failed: {}", e)))?;
            if !exists {
                return Err(TelegramError::Database(format!(
                    "Critical table '{}' is missing from existing database",
                    table
                )));
            }
        }
    }

    let extra_migrations: &[(i64, &str)] = &[
        (39, crate::db::mcp_oauth_store::MIGRATION_V39_MCP_OAUTH),
        (
            40,
            crate::db::remote_assist_store::MIGRATION_V40_REMOTE_ASSIST,
        ),
        (
            (ALL_MIGRATIONS.len() + 3) as i64,
            crate::db::automation_app_store::MIGRATION_V41_AUTOMATION_APPS,
        ),
        (
            (ALL_MIGRATIONS.len() + 4) as i64,
            fabushi_community::store::MIGRATION_V42_COMMUNITY_SQL,
        ),
        (
            43,
            crate::db::creations_store::MIGRATION_V43_CREATIONS_AND_CATALOG,
        ),
        (
            44,
            crate::db::marketplace_store::MIGRATION_V44_MARKETPLACE_CONNECTORS,
        ),
        (
            45,
            crate::db::schema_parity_extra::MIGRATION_V45_ACCOUNT_ISOLATION_OWNERSHIP,
        ),
        (46, crate::db::im_parity_store::MIGRATION_V46_M2_IM_CORE),
        (
            47,
            crate::db::schema_parity_extra::MIGRATION_V47_BOT_API_PARITY,
        ),
        (
            48,
            crate::db::atproto_bridge_store::MIGRATION_V47_BLUESKY_ATPROTO_BRIDGE,
        ),
        (
            49,
            crate::db::schema_parity_extra::MIGRATION_V49_CHAT_FOLDER_LINKS,
        ),
        (
            50,
            crate::db::schema_parity_extra::MIGRATION_V50_EFFECTS_AND_CHANNEL_VIEWS,
        ),
        (
            51,
            crate::db::billing_store::MIGRATION_V51_AI_BILLING_SUBSCRIPTIONS,
        ),
        (52, MIGRATION_V52_HOT_TABLE_INDEXES),
        (53, crate::db::schema::MIGRATION_V53_EXTENSION_SIGN_IN),
        (54, crate::db::fapp_store::MIGRATION_V54_FAPP_APPS),
        (55, MIGRATION_V55_CRON_WORKFLOW_METADATA),
        (
            56,
            crate::db::mcp_oauth_store::MIGRATION_V56_MCP_OAUTH_CONNECTORS,
        ),
        (
            57,
            crate::db::schema_parity_extra::MIGRATION_V54_MINIAPP_FAMAP_CAPABILITIES,
        ),
        (
            58,
            crate::db::computer_store::MIGRATION_V58_REMOTE_CONTROL_PRO,
        ),
        (
            59,
            crate::db::fapp_store::MIGRATION_V59_FAPP_STORE_SUBMISSIONS,
        ),
        (
            60,
            crate::db::miniapp_auth_payments_store::MIGRATION_V60_MINIAPP_AUTH_PAYMENTS,
        ),
        (
            61,
            crate::db::fapp_repo_store::MIGRATION_V61_MINIAPP_REPOS_AND_CHANNELS,
        ),
        (
            62,
            crate::db::moments_store::MIGRATION_V62_FABUSHI_MOMENTS,
        ),
        (63, crate::db::shop_store::MIGRATION_V63_FABUSHI_SHOP),
        (
            64,
            crate::db::fapp_domain_verify_store::MIGRATION_V64_MINIAPP_DOMAIN_VERIFY_AND_MODERATION,
        ),
        (
            65,
            crate::db::scenes_store::MIGRATION_V65_FABUSHI_CODE_SCENES,
        ),
        (
            66,
            crate::db::moments_store::MIGRATION_V66_MOMENTS_VIEWER_FEEDBACK,
        ),
        (
            67,
            crate::db::moderation_store::MIGRATION_V67_UNIFIED_AI_MODERATION,
        ),
        (
            68,
            crate::db::miniapp_auth_payments_store::MIGRATION_V68_MINIAPP_ENTITLEMENTS,
        ),
        (
            69,
            crate::db::scenes_store::MIGRATION_V69_SCENES_BOT_BINDING_AND_CLEANUP,
        ),
        (
            70,
            crate::db::moments_store::MIGRATION_V70_MOMENTS_PROACTIVE_BUTLER,
        ),
        (
            71,
            crate::db::schema::MIGRATION_V71_ALIPAY_UPSTREAM_LINKS,
        ),
        (
            72,
            crate::db::schema::MIGRATION_V72_TTL_EXPIRY_INDEXES,
        ),
        (
            73,
            "ALTER TABLE user_vault_key_envelopes ADD COLUMN schema_v INTEGER NOT NULL DEFAULT 1;
             ALTER TABLE user_vault_key_envelopes ADD COLUMN tier TEXT NOT NULL DEFAULT 'tier1';
             ALTER TABLE user_vault_key_envelopes ADD COLUMN zk INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE user_vault_key_envelopes ADD COLUMN device_key_id TEXT;
             ALTER TABLE user_vault_key_envelopes ADD COLUMN recovery_generation INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE user_vault_key_envelopes ADD COLUMN recovery_used INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE user_vault_items ADD COLUMN tier TEXT NOT NULL DEFAULT 'tier1';
             ALTER TABLE user_vault_items ADD COLUMN zk INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE user_vault_items ADD COLUMN custody_kdf_alg TEXT NOT NULL DEFAULT 'account_key_v1';",
        ),
    ];

    for (idx, &migration_sql) in ALL_MIGRATIONS.iter().enumerate() {
        let version = (idx + 1) as i64;
        apply_single_migration(conn, version, migration_sql)?;
    }

    for &(version, migration_sql) in extra_migrations {
        apply_single_migration(conn, version, migration_sql)?;
    }

    Ok(())
}

const MIGRATION_V52_HOT_TABLE_INDEXES: &str = r#"
CREATE INDEX IF NOT EXISTS idx_payment_receipts_trade_no ON payment_receipts(provider_trade_no);
CREATE INDEX IF NOT EXISTS idx_contacts_contact_user ON contacts(contact_user_id);
CREATE INDEX IF NOT EXISTS idx_drafts_chat_date ON drafts(chat_id, date_ms DESC);
CREATE INDEX IF NOT EXISTS idx_pinned_messages_chat_time ON pinned_messages(chat_id, pinned_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_e2ee_devices_device_id ON e2ee_devices(device_id);
CREATE INDEX IF NOT EXISTS idx_mini_app_cloud_storage_bot_user ON mini_app_cloud_storage(bot_user_id, user_id);
CREATE INDEX IF NOT EXISTS idx_mcp_oauth_clients_created ON mcp_oauth_clients(created_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_hermes_approvals_session_status ON hermes_approvals(session_id, status);
CREATE INDEX IF NOT EXISTS idx_hermes_approvals_status_created ON hermes_approvals(status, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_chat_members_chat_role ON chat_members(chat_id, role);
"#;

const MIGRATION_V55_CRON_WORKFLOW_METADATA: &str = r#"
ALTER TABLE hermes_cron_jobs ADD COLUMN execution_mode TEXT;
ALTER TABLE hermes_cron_jobs ADD COLUMN script_program TEXT;
ALTER TABLE hermes_cron_jobs ADD COLUMN script_args_json TEXT;
ALTER TABLE hermes_cron_jobs ADD COLUMN script_cwd TEXT;
ALTER TABLE hermes_cron_jobs ADD COLUMN inline_script TEXT;
ALTER TABLE hermes_cron_jobs ADD COLUMN interpreter TEXT;
ALTER TABLE hermes_cron_jobs ADD COLUMN workflow_json TEXT;
"#;

fn apply_single_migration(conn: &Connection, version: i64, migration_sql: &str) -> Result<()> {
    let already_applied: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = ?1)",
            [version],
            |row| row.get(0),
        )
        .unwrap_or(false);

    if !already_applied {
        if let Err(e) = conn.execute_batch(migration_sql) {
            let err_str = e.to_string();
            if err_str.contains("duplicate column name") {
                for stmt in migration_sql.split(';') {
                    let clean = stmt.trim();
                    if clean.is_empty() {
                        continue;
                    }
                    if let Err(stmt_err) = conn.execute_batch(clean) {
                        if !stmt_err.to_string().contains("duplicate column name") {
                            return Err(TelegramError::Database(format!(
                                "Migration v{} statement failed: {}",
                                version, stmt_err
                            )));
                        }
                    }
                }
            } else {
                return Err(TelegramError::Database(format!(
                    "Migration v{} failed: {}",
                    version, e
                )));
            }
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        conn.execute(
            "INSERT INTO _schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
            (version, now_ms),
        )
        .map_err(|e| {
            TelegramError::Database(format!("Failed to record migration v{}: {}", version, e))
        })?;
    }
    Ok(())
}
