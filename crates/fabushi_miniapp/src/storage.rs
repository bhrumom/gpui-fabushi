use crate::achievements::AchievementSystem;
use crate::platform_bridge::VerifiedFabushiIdentity;
use crate::state::{
    default_payment_plans, payment_plan_by_sku, BroadcastNodeDto, LeaderboardEntryDto,
    LockedPractice, PaymentOrderDto, PaymentPlanDto, PracticeRecordDto, PracticeStatsDto,
    SubjectStatsDto, UserProfileDto,
};
use crate::sutras::format_leaderboard_bytes;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

const DAY_SECS: i64 = 86_400;

/// Legacy fake seeded practitioner usernames that must be purged from existing databases.
const LEGACY_FAKE_SEED_USERNAMES: &[&str] = &[
    "lotus_master_bj",
    "prajna_dharma_tw",
    "bodhi_sea_sg",
    "avalokita_jp",
    "manjushri_us",
    "samantabhadra_uk",
    "amitabha_my",
    "kshitigarbha_kr",
];

pub struct MiniAppStorage {
    conn: Mutex<Connection>,
    db_path: PathBuf,
}

impl MiniAppStorage {
    /// Opens (or creates) the Global Fabushi MiniApp SQLite store.
    /// Accepts `Path::new(":memory:")` for isolated in-memory testing.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        let conn = if db_path == Path::new(":memory:") {
            Connection::open_in_memory().map_err(|e| format!("open in-memory sqlite: {e}"))?
        } else {
            if let Some(parent) = db_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("create miniapp db dir {}: {e}", parent.display()))?;
                }
            }
            let c = Connection::open(db_path)
                .map_err(|e| format!("open miniapp sqlite {}: {e}", db_path.display()))?;
            let _ = c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;");
            c
        };
        init_fabushi_tables(&conn).map_err(|e| format!("init fabushi tables: {e}"))?;
        Ok(Self {
            conn: Mutex::new(conn),
            db_path: db_path.to_path_buf(),
        })
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }
}

pub(crate) fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

pub(crate) fn now_epoch_secs() -> i64 {
    now_epoch_ms().div_euclid(1_000)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

pub(crate) fn format_rfc3339_ms(epoch_ms: i64) -> String {
    let secs = epoch_ms.div_euclid(1_000);
    let ms = epoch_ms.rem_euclid(1_000) as u32;
    let days = secs.div_euclid(DAY_SECS);
    let sod = secs.rem_euclid(DAY_SECS) as u32;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        sod / 3_600,
        (sod % 3_600) / 60,
        sod % 60
    )
}

fn format_ymd_ms(epoch_ms: i64) -> String {
    let days = epoch_ms.div_euclid(1_000).div_euclid(DAY_SECS);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn format_hm_ms(epoch_ms: i64) -> String {
    let sod = epoch_ms.div_euclid(1_000).rem_euclid(DAY_SECS) as u32;
    format!("{:02}:{:02}", sod / 3_600, (sod % 3_600) / 60)
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut acc = 0u32;
    for &b in bytes {
        acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(acc)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_ymd_days(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y = i64::from(parse_ascii_u32(&b[0..4])?);
    let m = parse_ascii_u32(&b[5..7])?;
    let d = parse_ascii_u32(&b[8..10])?;
    if !(1..=12).contains(&m) || !(1..=days_in_month(y, m)).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

/// Computes the true contiguous calendar-day streak ending at `today_ymd` (or `today - 1`
/// if the practitioner practiced yesterday and has not yet logged a session today).
pub fn compute_contiguous_streak_days(unique_dates_ymd: &BTreeSet<String>, today_ymd: &str) -> u64 {
    let day_indices: BTreeSet<i64> = unique_dates_ymd
        .iter()
        .filter_map(|s| parse_ymd_days(s))
        .collect();
    if day_indices.is_empty() {
        return 0;
    }
    let anchor = if let Some(today_idx) = parse_ymd_days(today_ymd) {
        if day_indices.contains(&today_idx) {
            today_idx
        } else if day_indices.contains(&(today_idx - 1)) {
            today_idx - 1
        } else {
            return 0;
        }
    } else {
        *day_indices.iter().next_back().unwrap_or(&0)
    };
    let mut streak = 0u64;
    let mut cursor = anchor;
    while day_indices.contains(&cursor) {
        streak = streak.saturating_add(1);
        cursor -= 1;
    }
    streak
}

fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let y = i64::from(parse_ascii_u32(&b[0..4])?);
    let m = parse_ascii_u32(&b[5..7])?;
    let d = parse_ascii_u32(&b[8..10])?;
    let hh = parse_ascii_u32(&b[11..13])?;
    let mm = parse_ascii_u32(&b[14..16])?;
    let ss = parse_ascii_u32(&b[17..19])?;
    if !(1..=12).contains(&m) || !(1..=days_in_month(y, m)).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let mut pos = 19;
    let mut millis = 0i64;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        while pos < b.len() && b[pos].is_ascii_digit() {
            pos += 1;
        }
        let frac = &b[start..pos];
        if frac.is_empty() {
            return None;
        }
        for i in 0..3 {
            millis = millis * 10 + i64::from(frac.get(i).copied().unwrap_or(b'0') - b'0');
        }
    }
    let offset_secs = match &b[pos..] {
        [b'Z' | b'z'] => 0i64,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] | [sign @ (b'+' | b'-'), h1, h2, m1, m2] => {
            let oh = parse_ascii_u32(&[*h1, *h2])?;
            let om = parse_ascii_u32(&[*m1, *m2])?;
            if oh > 23 || om > 59 {
                return None;
            }
            let total = i64::from(oh) * 3_600 + i64::from(om) * 60;
            if *sign == b'-' { -total } else { total }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, m, d) * DAY_SECS
        + i64::from(hh) * 3_600
        + i64::from(mm) * 60
        + i64::from(ss)
        - offset_secs;
    Some(secs * 1_000 + millis)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferRecordResult {
    pub session_id: String,
    pub verified_bytes: u64,
    pub sha256: String,
    pub delivered_nodes: Vec<String>,
    pub committed_at: String,
    pub total_transfer_bytes: u64,
    pub total_transfer_count: u64,
    pub profile: UserProfileDto,
    pub leaderboard: Vec<LeaderboardEntryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PracticeSaveResult {
    pub record: PracticeRecordDto,
    pub practice_stats: PracticeStatsDto,
    pub profile: UserProfileDto,
    pub unlocked_achievement_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowToggleResult {
    pub target_username: String,
    pub is_following: bool,
    pub follower_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapBundle {
    pub authenticated: bool,
    pub profile: UserProfileDto,
    pub locked_practice: Option<LockedPractice>,
    pub leaderboard: Vec<LeaderboardEntryDto>,
    pub practice_leaderboard: Vec<LeaderboardEntryDto>,
    pub practice_records: Vec<PracticeRecordDto>,
    pub practice_stats: PracticeStatsDto,
    pub unlocked_achievement_ids: Vec<String>,
    pub online_global_sending_count: u64,
    pub online_zen_room_count: u64,
    pub nodes: Vec<BroadcastNodeDto>,
    pub payment_plans: Vec<PaymentPlanDto>,
}

#[derive(Debug, Clone)]
pub struct StoredPaymentOrder {
    pub order_id: String,
    pub user_id: i64,
    pub openid: String,
    pub sku_id: String,
    pub kind: String,
    pub plan_id: Option<String>,
    pub title: String,
    pub amount_minor: i64,
    pub currency: String,
    pub allowed_rails: Vec<String>,
    pub rail: Option<String>,
    pub status: String,
    pub pay_token: Option<String>,
    pub expires_at_unix: i64,
    pub paid_at_unix: Option<i64>,
    pub fulfilled: bool,
}

impl StoredPaymentOrder {
    pub fn to_dto(&self) -> PaymentOrderDto {
        PaymentOrderDto {
            order_id: self.order_id.clone(),
            sku_id: self.sku_id.clone(),
            title: self.title.clone(),
            amount_minor: self.amount_minor,
            currency: self.currency.clone(),
            allowed_rails: self.allowed_rails.clone(),
            rail: self.rail.clone(),
            status: self.status.clone(),
            pay_token: self.pay_token.clone(),
            expires_at_unix: self.expires_at_unix,
            paid_at_unix: self.paid_at_unix,
        }
    }
}

fn ensure_column(conn: &Connection, table: &str, column: &str, alter_sql: &str) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(Result::ok)
        .collect();
    if !cols.iter().any(|c| c == column) {
        conn.execute(alter_sql, [])?;
    }
    Ok(())
}

/// Initializes all real `fabushi_*` SQLite tables, migrates legacy columns cleanly,
/// and removes any legacy fake `SEED_PRACTITIONERS` rows from pre-v1.5 databases.
pub fn init_fabushi_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS fabushi_profiles (
            user_id INTEGER PRIMARY KEY AUTOINCREMENT,
            openid TEXT UNIQUE,
            unionid TEXT,
            host_user_id INTEGER,
            username TEXT NOT NULL DEFAULT '',
            display_name TEXT NOT NULL DEFAULT '',
            avatar_url TEXT NOT NULL DEFAULT '',
            bio TEXT NOT NULL DEFAULT '',
            user_no INTEGER NOT NULL,
            is_vip INTEGER NOT NULL DEFAULT 0,
            vip_plan TEXT NOT NULL DEFAULT 'free',
            vip_expires_at TEXT,
            is_admin INTEGER NOT NULL DEFAULT 0,
            locked_practice_title TEXT,
            locked_practice_path TEXT,
            locked_practice_at TEXT,
            locale TEXT NOT NULL DEFAULT 'zh-CN',
            total_transfer_bytes INTEGER NOT NULL DEFAULT 0,
            total_transfer_count INTEGER NOT NULL DEFAULT 0,
            total_practice_sessions INTEGER NOT NULL DEFAULT 0,
            total_practice_minutes INTEGER NOT NULL DEFAULT 0,
            total_practice_chants INTEGER NOT NULL DEFAULT 0,
            consecutive_days INTEGER NOT NULL DEFAULT 0,
            last_practice_date TEXT,
            achievements_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_profiles_username ON fabushi_profiles(username);
        CREATE INDEX IF NOT EXISTS idx_fabushi_profiles_transfer_bytes ON fabushi_profiles(total_transfer_bytes DESC);

        CREATE TABLE IF NOT EXISTS fabushi_sessions (
            token_hash TEXT PRIMARY KEY,
            user_id INTEGER NOT NULL,
            openid TEXT NOT NULL,
            expires_at_unix INTEGER NOT NULL,
            revoked INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_sessions_user ON fabushi_sessions(user_id, expires_at_unix DESC);

        CREATE TABLE IF NOT EXISTS fabushi_transfer_logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            session_id TEXT,
            content_title TEXT NOT NULL,
            content_kind TEXT NOT NULL,
            target_countries_json TEXT NOT NULL,
            delivered_nodes_json TEXT NOT NULL DEFAULT '[]',
            bytes_sent INTEGER NOT NULL,
            beam_count INTEGER NOT NULL DEFAULT 1,
            sha256 TEXT NOT NULL DEFAULT '',
            verified INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_transfer_user ON fabushi_transfer_logs(user_id, created_at DESC);

        CREATE TABLE IF NOT EXISTS fabushi_payment_orders (
            order_id TEXT PRIMARY KEY,
            user_id INTEGER NOT NULL,
            openid TEXT NOT NULL,
            sku_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            plan_id TEXT,
            title TEXT NOT NULL,
            amount_minor INTEGER NOT NULL,
            currency TEXT NOT NULL,
            allowed_rails_json TEXT NOT NULL DEFAULT '[]',
            rail TEXT,
            status TEXT NOT NULL DEFAULT 'created',
            pay_token TEXT,
            expires_at_unix INTEGER NOT NULL DEFAULT 0,
            paid_at_unix INTEGER,
            fulfilled INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_payment_orders_user ON fabushi_payment_orders(user_id, created_at DESC);

        CREATE TABLE IF NOT EXISTS fabushi_practice_records (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            sutra_name TEXT NOT NULL,
            sutra_source TEXT NOT NULL DEFAULT 'auto',
            duration_minutes INTEGER NOT NULL DEFAULT 0,
            chant_count INTEGER NOT NULL DEFAULT 0,
            record_date TEXT NOT NULL,
            local_time TEXT NOT NULL DEFAULT '',
            is_manual INTEGER NOT NULL DEFAULT 0,
            notes TEXT,
            start_time TEXT,
            end_time TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_practice_user_date ON fabushi_practice_records(user_id, record_date DESC, id DESC);

        CREATE TABLE IF NOT EXISTS fabushi_follows (
            follower_user_id INTEGER NOT NULL,
            target_username TEXT NOT NULL,
            created_at TEXT NOT NULL,
            PRIMARY KEY (follower_user_id, target_username)
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_follows_target ON fabushi_follows(target_username);

        CREATE TABLE IF NOT EXISTS fabushi_online_heartbeats (
            session_key TEXT PRIMARY KEY,
            user_id INTEGER NOT NULL,
            activity_type TEXT NOT NULL,
            last_seen_epoch_secs INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_heartbeats_activity ON fabushi_online_heartbeats(activity_type, last_seen_epoch_secs);
        "#,
    )?;

    // Idempotent column migrations for existing pre-v1.5 databases.
    ensure_column(
        conn,
        "fabushi_profiles",
        "openid",
        "ALTER TABLE fabushi_profiles ADD COLUMN openid TEXT",
    )?;
    ensure_column(
        conn,
        "fabushi_profiles",
        "unionid",
        "ALTER TABLE fabushi_profiles ADD COLUMN unionid TEXT",
    )?;
    ensure_column(
        conn,
        "fabushi_profiles",
        "host_user_id",
        "ALTER TABLE fabushi_profiles ADD COLUMN host_user_id INTEGER",
    )?;
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_fabushi_profiles_openid ON fabushi_profiles(openid) WHERE openid IS NOT NULL",
        [],
    )?;
    ensure_column(
        conn,
        "fabushi_transfer_logs",
        "session_id",
        "ALTER TABLE fabushi_transfer_logs ADD COLUMN session_id TEXT",
    )?;
    ensure_column(
        conn,
        "fabushi_transfer_logs",
        "delivered_nodes_json",
        "ALTER TABLE fabushi_transfer_logs ADD COLUMN delivered_nodes_json TEXT NOT NULL DEFAULT '[]'",
    )?;
    ensure_column(
        conn,
        "fabushi_transfer_logs",
        "sha256",
        "ALTER TABLE fabushi_transfer_logs ADD COLUMN sha256 TEXT NOT NULL DEFAULT ''",
    )?;
    ensure_column(
        conn,
        "fabushi_transfer_logs",
        "verified",
        "ALTER TABLE fabushi_transfer_logs ADD COLUMN verified INTEGER NOT NULL DEFAULT 1",
    )?;
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_fabushi_transfer_session_id ON fabushi_transfer_logs(session_id) WHERE session_id IS NOT NULL",
        [],
    )?;

    purge_legacy_fake_seed_rows(conn)?;
    Ok(())
}

fn purge_legacy_fake_seed_rows(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM fabushi_practice_records WHERE user_id BETWEEN 9000001 AND 9000008",
        [],
    )?;
    conn.execute(
        "DELETE FROM fabushi_profiles WHERE user_id BETWEEN 9000001 AND 9000008",
        [],
    )?;
    for uname in LEGACY_FAKE_SEED_USERNAMES {
        conn.execute(
            "DELETE FROM fabushi_follows WHERE target_username = ?1",
            params![uname],
        )?;
        conn.execute(
            "DELETE FROM fabushi_profiles WHERE username = ?1 AND openid IS NULL",
            params![uname],
        )?;
    }
    Ok(())
}

fn derive_user_no(seed: &str) -> i64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in seed.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    10_000 + (hash % 900_000) as i64
}

/// Upserts a real verified Fabushi identity keyed by `openid` and returns the authoritative profile.
/// Never auto-grants `is_admin` or `is_vip` from user IDs.
pub fn upsert_verified_identity(
    conn: &Connection,
    identity: &VerifiedFabushiIdentity,
) -> rusqlite::Result<UserProfileDto> {
    let openid = identity.openid.trim();
    let now_str = format_rfc3339_ms(now_epoch_ms());
    let clean_username = match identity.username.trim() {
        "" => format!("fb_{}", openid.chars().take(8).collect::<String>()),
        s => s.to_string(),
    };
    let clean_display = match identity.display_name.trim() {
        "" => clean_username.clone(),
        s => s.to_string(),
    };
    let avatar = identity.avatar_url.trim();

    let existing_by_openid: Option<i64> = conn
        .query_row(
            "SELECT user_id FROM fabushi_profiles WHERE openid = ?1",
            params![openid],
            |r| r.get(0),
        )
        .optional()?;

    let user_id = if let Some(uid) = existing_by_openid {
        conn.execute(
            r#"
            UPDATE fabushi_profiles
            SET unionid = COALESCE(?2, unionid),
                host_user_id = COALESCE(?3, host_user_id),
                username = CASE WHEN ?4 != '' THEN ?4 ELSE username END,
                display_name = CASE WHEN display_name = '' OR display_name = username THEN ?5 ELSE display_name END,
                avatar_url = CASE WHEN ?6 != '' THEN ?6 ELSE avatar_url END,
                updated_at = ?7
            WHERE user_id = ?1"#,
            params![
                uid,
                identity.unionid.as_deref(),
                identity.host_user_id,
                clean_username,
                clean_display,
                avatar,
                now_str
            ],
        )?;
        uid
    } else if let Some(host_uid) = identity.host_user_id.filter(|&id| id > 0) {
        let existing_legacy: Option<i64> = conn
            .query_row(
                "SELECT user_id FROM fabushi_profiles WHERE user_id = ?1 AND (openid IS NULL OR openid = '')",
                params![host_uid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(uid) = existing_legacy {
            conn.execute(
                r#"
                UPDATE fabushi_profiles
                SET openid = ?2,
                    unionid = COALESCE(?3, unionid),
                    host_user_id = ?4,
                    username = CASE WHEN ?5 != '' THEN ?5 ELSE username END,
                    display_name = CASE WHEN display_name = '' OR display_name = username THEN ?6 ELSE display_name END,
                    avatar_url = CASE WHEN ?7 != '' THEN ?7 ELSE avatar_url END,
                    updated_at = ?8
                WHERE user_id = ?1"#,
                params![
                    uid,
                    openid,
                    identity.unionid.as_deref(),
                    host_uid,
                    clean_username,
                    clean_display,
                    avatar,
                    now_str
                ],
            )?;
            uid
        } else {
            let user_no = derive_user_no(openid);
            conn.execute(
                r#"
                INSERT INTO fabushi_profiles (
                    openid, unionid, host_user_id, username, display_name, avatar_url, bio, user_no,
                    is_vip, vip_plan, vip_expires_at, is_admin, locale, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', ?7, 0, 'free', NULL, 0, 'zh-CN', ?8)"#,
                params![
                    openid,
                    identity.unionid.as_deref(),
                    host_uid,
                    clean_username,
                    clean_display,
                    avatar,
                    user_no,
                    now_str
                ],
            )?;
            conn.last_insert_rowid()
        }
    } else {
        let user_no = derive_user_no(openid);
        conn.execute(
            r#"
            INSERT INTO fabushi_profiles (
                openid, unionid, host_user_id, username, display_name, avatar_url, bio, user_no,
                is_vip, vip_plan, vip_expires_at, is_admin, locale, updated_at
            ) VALUES (?1, ?2, NULL, ?3, ?4, ?5, '', ?6, 0, 'free', NULL, 0, 'zh-CN', ?7)"#,
            params![
                openid,
                identity.unionid.as_deref(),
                clean_username,
                clean_display,
                avatar,
                user_no,
                now_str
            ],
        )?;
        conn.last_insert_rowid()
    };

    get_profile(conn, user_id)
}

pub fn create_session(
    conn: &Connection,
    token_hash: &str,
    user_id: i64,
    openid: &str,
    expires_at_unix: i64,
) -> rusqlite::Result<()> {
    let now_str = format_rfc3339_ms(now_epoch_ms());
    let now_secs = now_epoch_secs();
    let _ = conn.execute(
        "DELETE FROM fabushi_sessions WHERE expires_at_unix < ?1 OR revoked = 1",
        params![now_secs - 3600],
    );
    conn.execute(
        r#"
        INSERT OR REPLACE INTO fabushi_sessions (token_hash, user_id, openid, expires_at_unix, revoked, created_at)
        VALUES (?1, ?2, ?3, ?4, 0, ?5)"#,
        params![token_hash, user_id, openid, expires_at_unix, now_str],
    )?;
    Ok(())
}

pub fn lookup_active_session(
    conn: &Connection,
    token_hash: &str,
    now_unix: i64,
) -> rusqlite::Result<Option<(i64, String)>> {
    conn.query_row(
        r#"
        SELECT user_id, openid
        FROM fabushi_sessions
        WHERE token_hash = ?1 AND revoked = 0 AND expires_at_unix > ?2"#,
        params![token_hash, now_unix],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

pub fn revoke_session(conn: &Connection, token_hash: &str) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE fabushi_sessions SET revoked = 1 WHERE token_hash = ?1",
        params![token_hash],
    )?;
    Ok(changed > 0)
}

pub fn get_host_user_id(conn: &Connection, user_id: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT host_user_id FROM fabushi_profiles WHERE user_id = ?1",
        params![user_id],
        |r| r.get::<_, Option<i64>>(0),
    )
    .optional()
    .map(|opt| opt.flatten().filter(|&id| id > 0))
}

pub fn get_profile(conn: &Connection, user_id: i64) -> rusqlite::Result<UserProfileDto> {
    let now_ms = now_epoch_ms();
    conn.query_row(
        r#"
        SELECT user_id, COALESCE(openid, ''), username, display_name, avatar_url, bio, user_no,
               is_vip, vip_plan, vip_expires_at, is_admin, locale,
               total_transfer_bytes, total_transfer_count,
               total_practice_sessions, total_practice_minutes, total_practice_chants,
               consecutive_days, locked_practice_title
        FROM fabushi_profiles WHERE user_id = ?1"#,
        params![user_id],
        |row| {
            let raw_is_vip = row.get::<_, i64>(7)? != 0;
            let vip_expires_at: Option<String> = row.get(9)?;
            let vip_still_valid = match vip_expires_at.as_deref().and_then(parse_rfc3339_ms) {
                Some(exp_ms) => exp_ms > now_ms,
                None => false,
            };
            let effective_vip = raw_is_vip && vip_still_valid;
            Ok(UserProfileDto {
                authenticated: true,
                openid: row.get(1)?,
                user_id: row.get(0)?,
                username: row.get(2)?,
                display_name: row.get(3)?,
                avatar_url: row.get(4)?,
                bio: row.get(5)?,
                user_no: row.get(6)?,
                is_vip: effective_vip,
                vip_plan: if effective_vip {
                    row.get(8)?
                } else {
                    "free".to_string()
                },
                vip_expires_at,
                is_admin: row.get::<_, i64>(10)? != 0,
                locale: row.get(11)?,
                total_transfer_bytes: row.get::<_, i64>(12)?.max(0) as u64,
                total_transfer_count: row.get::<_, i64>(13)?.max(0) as u64,
                total_practice_sessions: row.get::<_, i64>(14)?.max(0) as u64,
                total_practice_minutes: row.get::<_, i64>(15)?.max(0) as u64,
                total_practice_chants: row.get::<_, i64>(16)?.max(0) as u64,
                consecutive_days: row.get::<_, i64>(17)?.max(0) as u64,
                locked_practice_title: row.get(18)?,
            })
        },
    )
}

pub fn get_locked_practice(
    conn: &Connection,
    user_id: i64,
) -> rusqlite::Result<Option<LockedPractice>> {
    conn.query_row(
        "SELECT locked_practice_title, locked_practice_path, locked_practice_at FROM fabushi_profiles WHERE user_id = ?1",
        params![user_id],
        |row| {
            let title: Option<String> = row.get(0)?;
            let path: Option<String> = row.get(1)?;
            let at: Option<String> = row.get(2)?;
            Ok(title.filter(|t| !t.trim().is_empty()).map(|t| {
                let category = crate::sutras::sutra_by_title(&t)
                    .map(|s| s.category.clone())
                    .unwrap_or_else(|| "自选功课".to_string());
                LockedPractice {
                    file_path: path.unwrap_or_else(|| format!("manual:{t}")),
                    selected_at_ms: at.as_deref().and_then(parse_rfc3339_ms).unwrap_or(0),
                    title: t,
                    category,
                    is_locked: true,
                }
            }))
        },
    )
    .optional()
    .map(Option::flatten)
}

pub fn get_unlocked_achievements(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<String>> {
    let json_str: Option<String> = conn
        .query_row(
            "SELECT achievements_json FROM fabushi_profiles WHERE user_id = ?1",
            params![user_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(json_str
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default())
}

pub fn update_profile(
    conn: &Connection,
    user_id: i64,
    display_name: Option<&str>,
    bio: Option<&str>,
    locked_practice: Option<&LockedPractice>,
    locale: Option<&str>,
) -> rusqlite::Result<(UserProfileDto, Option<LockedPractice>)> {
    let now_str = format_rfc3339_ms(now_epoch_ms());
    if let Some(clean) = display_name.map(str::trim).filter(|s| !s.is_empty()) {
        conn.execute(
            "UPDATE fabushi_profiles SET display_name = ?2, updated_at = ?3 WHERE user_id = ?1",
            params![user_id, clean, now_str],
        )?;
    }
    if let Some(bio_text) = bio {
        conn.execute(
            "UPDATE fabushi_profiles SET bio = ?2, updated_at = ?3 WHERE user_id = ?1",
            params![user_id, bio_text.trim(), now_str],
        )?;
    }
    if let Some(loc) = locale {
        let clean_loc = if loc.trim().to_ascii_lowercase().starts_with("en") {
            "en"
        } else {
            "zh-CN"
        };
        conn.execute(
            "UPDATE fabushi_profiles SET locale = ?2, updated_at = ?3 WHERE user_id = ?1",
            params![user_id, clean_loc, now_str],
        )?;
    }
    if let Some(lp) = locked_practice {
        // Enforce 一门深入 permanent lock: only set if not already locked.
        if get_locked_practice(conn, user_id)?.is_none() && !lp.title.trim().is_empty() {
            conn.execute(
                r#"
                UPDATE fabushi_profiles
                SET locked_practice_title = ?2, locked_practice_path = ?3,
                    locked_practice_at = ?4, updated_at = ?4
                WHERE user_id = ?1"#,
                params![user_id, lp.title.trim(), lp.file_path, now_str],
            )?;
        }
    }
    Ok((get_profile(conn, user_id)?, get_locked_practice(conn, user_id)?))
}

/// Persists a real SHA-256 verified chunked transfer receipt idempotently by `session_id`.
#[allow(clippy::too_many_arguments)]
pub fn record_verified_transfer(
    conn: &Connection,
    user_id: i64,
    session_id: &str,
    content_title: &str,
    content_kind: &str,
    target_countries: &[String],
    delivered_nodes: &[String],
    verified_bytes: u64,
    sha256: &str,
) -> rusqlite::Result<TransferRecordResult> {
    record_verified_transfer_with_options(
        conn,
        user_id,
        session_id,
        content_title,
        content_kind,
        target_countries,
        delivered_nodes,
        verified_bytes,
        sha256,
        true,
    )
}

/// Persists a real SHA-256 verified transfer receipt idempotently by `session_id`, optionally
/// skipping the top-50 correlated leaderboard query when `include_leaderboard` is `false`.
#[allow(clippy::too_many_arguments)]
pub fn record_verified_transfer_with_options(
    conn: &Connection,
    user_id: i64,
    session_id: &str,
    content_title: &str,
    content_kind: &str,
    target_countries: &[String],
    delivered_nodes: &[String],
    verified_bytes: u64,
    sha256: &str,
    include_leaderboard: bool,
) -> rusqlite::Result<TransferRecordResult> {
    let now_str = format_rfc3339_ms(now_epoch_ms());
    let targets_json =
        serde_json::to_string(target_countries).unwrap_or_else(|_| "[\"ALL\"]".to_string());
    let nodes_json = serde_json::to_string(delivered_nodes).unwrap_or_else(|_| "[]".to_string());
    let safe_bytes = verified_bytes.min(i64::MAX as u64) as i64;
    let beam_count = delivered_nodes.len().max(1) as i64;

    let inserted = conn.execute(
        r#"
        INSERT OR IGNORE INTO fabushi_transfer_logs (
            user_id, session_id, content_title, content_kind, target_countries_json,
            delivered_nodes_json, bytes_sent, beam_count, sha256, verified, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10)"#,
        params![
            user_id,
            session_id,
            content_title,
            content_kind,
            targets_json,
            nodes_json,
            safe_bytes,
            beam_count,
            sha256,
            now_str
        ],
    )?;

    if inserted > 0 {
        conn.execute(
            r#"
            UPDATE fabushi_profiles
            SET total_transfer_bytes = total_transfer_bytes + ?2,
                total_transfer_count = total_transfer_count + 1,
                updated_at = ?3
            WHERE user_id = ?1"#,
            params![user_id, safe_bytes, now_str],
        )?;
    }

    let profile = get_profile(conn, user_id)?;
    let leaderboard = if include_leaderboard {
        get_global_leaderboard(conn, Some(user_id), 50)?
    } else {
        Vec::new()
    };
    Ok(TransferRecordResult {
        session_id: session_id.to_string(),
        verified_bytes,
        sha256: sha256.to_string(),
        delivered_nodes: delivered_nodes.to_vec(),
        committed_at: now_str,
        total_transfer_bytes: profile.total_transfer_bytes,
        total_transfer_count: profile.total_transfer_count,
        profile,
        leaderboard,
    })
}

/// Inserts a newly created platform payment order into local tracking storage (unpaid).
#[allow(clippy::too_many_arguments)]
pub fn insert_payment_order(
    conn: &Connection,
    order_id: &str,
    user_id: i64,
    openid: &str,
    sku_id: &str,
    kind: &str,
    plan_id: Option<&str>,
    title: &str,
    amount_minor: i64,
    currency: &str,
    allowed_rails: &[String],
    pay_token: Option<&str>,
    expires_at_unix: i64,
) -> rusqlite::Result<StoredPaymentOrder> {
    let now_str = format_rfc3339_ms(now_epoch_ms());
    let rails_json = serde_json::to_string(allowed_rails).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
        r#"
        INSERT OR IGNORE INTO fabushi_payment_orders (
            order_id, user_id, openid, sku_id, kind, plan_id, title,
            amount_minor, currency, allowed_rails_json, rail, status, pay_token,
            expires_at_unix, paid_at_unix, fulfilled, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, 'created', ?11, ?12, NULL, 0, ?13, ?13)"#,
        params![
            order_id,
            user_id,
            openid,
            sku_id,
            kind,
            plan_id,
            title,
            amount_minor,
            currency,
            rails_json,
            pay_token,
            expires_at_unix,
            now_str
        ],
    )?;
    get_payment_order(conn, order_id)?
        .ok_or(rusqlite::Error::QueryReturnedNoRows)
}

fn row_to_payment_order(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredPaymentOrder> {
    let rails_raw: String = row.get(9)?;
    let allowed_rails: Vec<String> = serde_json::from_str(&rails_raw).unwrap_or_default();
    Ok(StoredPaymentOrder {
        order_id: row.get(0)?,
        user_id: row.get(1)?,
        openid: row.get(2)?,
        sku_id: row.get(3)?,
        kind: row.get(4)?,
        plan_id: row.get(5)?,
        title: row.get(6)?,
        amount_minor: row.get(7)?,
        currency: row.get(8)?,
        allowed_rails,
        rail: row.get(10)?,
        status: row.get(11)?,
        pay_token: row.get(12)?,
        expires_at_unix: row.get(13)?,
        paid_at_unix: row.get(14)?,
        fulfilled: row.get::<_, i64>(15)? != 0,
    })
}

const PAYMENT_ORDER_COLS: &str = "order_id, user_id, openid, sku_id, kind, plan_id, title, amount_minor, currency, allowed_rails_json, rail, status, pay_token, expires_at_unix, paid_at_unix, fulfilled";

pub fn get_payment_order(
    conn: &Connection,
    order_id: &str,
) -> rusqlite::Result<Option<StoredPaymentOrder>> {
    let sql = format!("SELECT {PAYMENT_ORDER_COLS} FROM fabushi_payment_orders WHERE order_id = ?1");
    conn.query_row(&sql, params![order_id], row_to_payment_order)
        .optional()
}

pub fn update_payment_order_status(
    conn: &Connection,
    order_id: &str,
    status: &str,
    rail: Option<&str>,
) -> rusqlite::Result<()> {
    let now_str = format_rfc3339_ms(now_epoch_ms());
    conn.execute(
        "UPDATE fabushi_payment_orders SET status = ?2, rail = COALESCE(?3, rail), updated_at = ?4 WHERE order_id = ?1 AND fulfilled = 0",
        params![order_id, status, rail, now_str],
    )?;
    Ok(())
}

pub fn list_payment_orders(
    conn: &Connection,
    user_id: i64,
    limit: usize,
) -> rusqlite::Result<Vec<PaymentOrderDto>> {
    let sql = format!(
        "SELECT {PAYMENT_ORDER_COLS} FROM fabushi_payment_orders WHERE user_id = ?1 ORDER BY created_at DESC LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![user_id, limit.clamp(1, 100) as i64], row_to_payment_order)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?.to_dto());
    }
    Ok(out)
}

/// Atomically & idempotently marks a platform-verified `paid` order as fulfilled and grants
/// the corresponding VIP duration (if `kind == "vip"`).
pub fn fulfill_verified_payment_order(
    conn: &Connection,
    order_id: &str,
    user_id: i64,
    rail: Option<&str>,
    paid_at_unix: Option<i64>,
) -> rusqlite::Result<(PaymentOrderDto, UserProfileDto)> {
    let existing = get_payment_order(conn, order_id)?
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    if existing.user_id != user_id {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }

    let now_ms = now_epoch_ms();
    let now_str = format_rfc3339_ms(now_ms);
    let paid_ts = paid_at_unix.unwrap_or_else(|| now_ms.div_euclid(1_000));

    let transitioned = conn.execute(
        r#"
        UPDATE fabushi_payment_orders
        SET status = 'paid',
            rail = COALESCE(?2, rail),
            paid_at_unix = ?3,
            fulfilled = 1,
            updated_at = ?4
        WHERE order_id = ?1 AND user_id = ?5 AND fulfilled = 0"#,
        params![order_id, rail, paid_ts, now_str, user_id],
    )?;

    if transitioned > 0 && existing.kind == "vip" {
        let duration_days = payment_plan_by_sku(&existing.sku_id)
            .map(|p| i64::from(p.duration_days))
            .unwrap_or(30)
            .max(1);
        let plan_label = existing
            .plan_id
            .clone()
            .unwrap_or_else(|| existing.sku_id.clone());

        let prev_exp: Option<String> = conn
            .query_row(
                "SELECT vip_expires_at FROM fabushi_profiles WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let base_ms = prev_exp
            .as_deref()
            .and_then(parse_rfc3339_ms)
            .filter(|&exp| exp > now_ms)
            .unwrap_or(now_ms);
        let new_expires_at = format_rfc3339_ms(base_ms + duration_days * DAY_SECS * 1_000);

        conn.execute(
            r#"
            UPDATE fabushi_profiles
            SET is_vip = 1, vip_plan = ?2, vip_expires_at = ?3, updated_at = ?4
            WHERE user_id = ?1"#,
            params![user_id, plan_label, new_expires_at, now_str],
        )?;
    }

    let updated = get_payment_order(conn, order_id)?
        .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let profile = get_profile(conn, user_id)?;
    Ok((updated.to_dto(), profile))
}

#[allow(clippy::too_many_arguments)]
pub fn record_practice_session(
    conn: &Connection,
    user_id: i64,
    sutra: &str,
    duration_minutes: u32,
    chant_count: u32,
    start_time_ms: Option<i64>,
    end_time_ms: Option<i64>,
    notes: Option<&str>,
) -> rusqlite::Result<PracticeSaveResult> {
    let now_ms = now_epoch_ms();
    let now_str = format_rfc3339_ms(now_ms);
    let record_date = format_ymd_ms(now_ms);
    let local_time = format_hm_ms(now_ms);
    let start_iso = start_time_ms.map(format_rfc3339_ms);
    let end_iso = end_time_ms.map(format_rfc3339_ms);
    let clean_notes = notes.map(str::trim).filter(|s| !s.is_empty());

    conn.execute(
        r#"
        INSERT INTO fabushi_practice_records (
            user_id, sutra_name, sutra_source, duration_minutes, chant_count,
            record_date, local_time, is_manual, notes, start_time, end_time, created_at
        ) VALUES (?1, ?2, 'auto', ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10)"#,
        params![
            user_id,
            sutra,
            duration_minutes as i64,
            chant_count as i64,
            record_date,
            local_time,
            clean_notes,
            start_iso,
            end_iso,
            now_str,
        ],
    )?;
    let record_id = conn.last_insert_rowid();

    let (prev_sessions, prev_mins, prev_chants, prev_ach_json): (i64, i64, i64, String) =
        conn.query_row(
            r#"
            SELECT total_practice_sessions, total_practice_minutes, total_practice_chants, achievements_json
            FROM fabushi_profiles WHERE user_id = ?1"#,
            params![user_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

    let stats_after_insert = compute_practice_stats(conn, user_id)?;
    let new_streak = stats_after_insert.consecutive_days as i64;

    let existing_unlocked: Vec<String> = serde_json::from_str(&prev_ach_json).unwrap_or_default();
    let mut ach_sys = AchievementSystem::from_persisted(
        prev_sessions.max(0) as u64,
        prev_mins.max(0) as u64,
        prev_chants.max(0) as u64,
        new_streak.max(0) as u64,
        None,
        existing_unlocked,
    );
    let _ = ach_sys.on_session_start(now_ms as f64, 0);
    let _ = ach_sys.on_session_end(
        (duration_minutes as u64) * 60,
        chant_count as u64,
        sutra,
        now_ms as f64,
    );
    let unlocked_ids = ach_sys.unlocked_list();
    let ach_json = serde_json::to_string(&unlocked_ids).unwrap_or_else(|_| "[]".to_string());

    conn.execute(
        r#"
        UPDATE fabushi_profiles
        SET total_practice_sessions = ?2,
            total_practice_minutes = ?3,
            total_practice_chants = ?4,
            consecutive_days = ?5,
            last_practice_date = ?6,
            achievements_json = ?7,
            updated_at = ?8
        WHERE user_id = ?1"#,
        params![
            user_id,
            stats_after_insert.total_records as i64,
            stats_after_insert.total_duration_minutes as i64,
            stats_after_insert.total_count as i64,
            new_streak,
            record_date,
            ach_json,
            now_str
        ],
    )?;

    let record =
        get_practice_record_by_id(conn, user_id, record_id)?.expect("inserted record exists");
    Ok(PracticeSaveResult {
        record,
        practice_stats: stats_after_insert,
        profile: get_profile(conn, user_id)?,
        unlocked_achievement_ids: unlocked_ids,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn create_manual_practice_record(
    conn: &Connection,
    user_id: i64,
    sutra_name: &str,
    chant_count: u32,
    duration_minutes: u32,
    record_date: &str,
    local_time: &str,
    notes: Option<&str>,
) -> rusqlite::Result<(PracticeRecordDto, PracticeStatsDto)> {
    let now_ms = now_epoch_ms();
    let now_str = format_rfc3339_ms(now_ms);
    let date_val = match record_date.trim() {
        "" => format_ymd_ms(now_ms),
        s => s.to_string(),
    };
    let time_val = match local_time.trim() {
        "" => format_hm_ms(now_ms),
        s => s.to_string(),
    };
    let clean_notes = notes.map(str::trim).filter(|s| !s.is_empty());

    conn.execute(
        r#"
        INSERT INTO fabushi_practice_records (
            user_id, sutra_name, sutra_source, duration_minutes, chant_count,
            record_date, local_time, is_manual, notes, created_at
        ) VALUES (?1, ?2, 'custom', ?3, ?4, ?5, ?6, 1, ?7, ?8)"#,
        params![
            user_id,
            sutra_name.trim(),
            duration_minutes as i64,
            chant_count as i64,
            date_val,
            time_val,
            clean_notes,
            now_str
        ],
    )?;
    let record_id = conn.last_insert_rowid();
    let stats = recompute_profile_practice_totals(conn, user_id)?;
    let record =
        get_practice_record_by_id(conn, user_id, record_id)?.expect("created record exists");
    Ok((record, stats))
}

#[allow(clippy::too_many_arguments)]
pub fn update_practice_record(
    conn: &Connection,
    user_id: i64,
    record_id: i64,
    sutra_name: &str,
    chant_count: u32,
    duration_minutes: u32,
    record_date: &str,
    local_time: &str,
    notes: Option<&str>,
) -> rusqlite::Result<Option<(PracticeRecordDto, PracticeStatsDto)>> {
    let clean_notes = notes.map(str::trim).filter(|s| !s.is_empty());
    let updated = conn.execute(
        r#"
        UPDATE fabushi_practice_records
        SET sutra_name = ?3, chant_count = ?4, duration_minutes = ?5,
            record_date = ?6, local_time = ?7, notes = ?8
        WHERE id = ?1 AND user_id = ?2"#,
        params![
            record_id,
            user_id,
            sutra_name.trim(),
            chant_count as i64,
            duration_minutes as i64,
            record_date.trim(),
            local_time.trim(),
            clean_notes
        ],
    )?;
    if updated == 0 {
        return Ok(None);
    }
    let stats = recompute_profile_practice_totals(conn, user_id)?;
    let record = get_practice_record_by_id(conn, user_id, record_id)?;
    Ok(record.map(|r| (r, stats)))
}

pub fn delete_practice_record(
    conn: &Connection,
    user_id: i64,
    record_id: i64,
) -> rusqlite::Result<(bool, PracticeStatsDto)> {
    let deleted = conn.execute(
        "DELETE FROM fabushi_practice_records WHERE id = ?1 AND user_id = ?2",
        params![record_id, user_id],
    )?;
    let stats = recompute_profile_practice_totals(conn, user_id)?;
    Ok((deleted > 0, stats))
}

fn recompute_profile_practice_totals(
    conn: &Connection,
    user_id: i64,
) -> rusqlite::Result<PracticeStatsDto> {
    let stats = compute_practice_stats(conn, user_id)?;
    let latest_date: Option<String> = conn
        .query_row(
            "SELECT MAX(record_date) FROM fabushi_practice_records WHERE user_id = ?1",
            params![user_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    conn.execute(
        r#"
        UPDATE fabushi_profiles
        SET total_practice_sessions = ?2,
            total_practice_minutes = ?3,
            total_practice_chants = ?4,
            consecutive_days = ?5,
            last_practice_date = ?6,
            updated_at = ?7
        WHERE user_id = ?1"#,
        params![
            user_id,
            stats.total_records as i64,
            stats.total_duration_minutes as i64,
            stats.total_count as i64,
            stats.consecutive_days as i64,
            latest_date,
            format_rfc3339_ms(now_epoch_ms())
        ],
    )?;
    Ok(stats)
}

const PRACTICE_RECORD_COLS: &str = "id, sutra_name, sutra_source, duration_minutes, chant_count, record_date, local_time, is_manual, notes, start_time, end_time, created_at";

fn get_practice_record_by_id(
    conn: &Connection,
    user_id: i64,
    record_id: i64,
) -> rusqlite::Result<Option<PracticeRecordDto>> {
    let sql = format!(
        "SELECT {PRACTICE_RECORD_COLS} FROM fabushi_practice_records WHERE id = ?1 AND user_id = ?2"
    );
    conn.query_row(&sql, params![record_id, user_id], row_to_practice_record)
        .optional()
}

fn row_to_practice_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<PracticeRecordDto> {
    Ok(PracticeRecordDto {
        id: row.get(0)?,
        sutra_name: row.get(1)?,
        sutra_source: row.get(2)?,
        duration_minutes: row.get::<_, i64>(3)?.max(0) as u32,
        chant_count: row.get::<_, i64>(4)?.max(0) as u32,
        record_date: row.get(5)?,
        local_time: row.get(6)?,
        is_manual: row.get::<_, i64>(7)? != 0,
        notes: row.get(8)?,
        start_time: row.get(9)?,
        end_time: row.get(10)?,
        created_at: row.get(11)?,
    })
}

pub fn list_practice_records(
    conn: &Connection,
    user_id: i64,
    limit: usize,
    offset: usize,
) -> rusqlite::Result<Vec<PracticeRecordDto>> {
    let sql = format!(
        "SELECT {PRACTICE_RECORD_COLS} FROM fabushi_practice_records WHERE user_id = ?1 ORDER BY record_date DESC, id DESC LIMIT ?2 OFFSET ?3"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        params![user_id, limit as i64, offset as i64],
        row_to_practice_record,
    )?;
    rows.collect()
}

pub fn compute_practice_stats(
    conn: &Connection,
    user_id: i64,
) -> rusqlite::Result<PracticeStatsDto> {
    let today_str = format_ymd_ms(now_epoch_ms());
    let records = list_practice_records(conn, user_id, 1_000, 0)?;

    let (mut today_sutra, mut today_count, mut today_duration) = (None, 0_u64, 0_u64);
    let (mut total_count, mut total_duration) = (0_u64, 0_u64);
    let mut unique_days: BTreeSet<String> = BTreeSet::new();
    let mut by_subj: HashMap<String, (u64, u64, BTreeSet<String>)> = HashMap::new();

    for r in &records {
        total_count += u64::from(r.chant_count);
        total_duration += u64::from(r.duration_minutes);
        unique_days.insert(r.record_date.clone());
        if r.record_date == today_str {
            if today_sutra.is_none() {
                today_sutra = Some(r.sutra_name.clone());
            }
            today_count += u64::from(r.chant_count);
            today_duration += u64::from(r.duration_minutes);
        }
        let entry = by_subj.entry(r.sutra_name.clone()).or_default();
        entry.0 += u64::from(r.chant_count);
        entry.1 += u64::from(r.duration_minutes);
        entry.2.insert(r.record_date.clone());
    }

    let mut by_subject: Vec<SubjectStatsDto> = by_subj
        .into_iter()
        .map(|(sutra_name, (count, duration_minutes, days))| SubjectStatsDto {
            sutra_name,
            count,
            duration_minutes,
            days: days.len() as u64,
        })
        .collect();
    by_subject.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.sutra_name.cmp(&b.sutra_name))
    });

    let consecutive_days = compute_contiguous_streak_days(&unique_days, &today_str);

    Ok(PracticeStatsDto {
        today_sutra,
        today_count,
        today_duration_minutes: today_duration,
        total_records: records.len() as u64,
        total_count,
        total_duration_minutes: total_duration,
        total_days: unique_days.len() as u64,
        consecutive_days,
        by_subject,
    })
}

pub fn toggle_follow(
    conn: &Connection,
    follower_user_id: i64,
    target_username: &str,
) -> rusqlite::Result<FollowToggleResult> {
    let target = target_username.trim().to_string();
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM fabushi_follows WHERE follower_user_id = ?1 AND target_username = ?2",
            params![follower_user_id, target],
            |r| r.get(0),
        )
        .optional()?;
    let is_following = if exists.is_some() {
        conn.execute(
            "DELETE FROM fabushi_follows WHERE follower_user_id = ?1 AND target_username = ?2",
            params![follower_user_id, target],
        )?;
        false
    } else {
        conn.execute(
            "INSERT OR IGNORE INTO fabushi_follows (follower_user_id, target_username, created_at) VALUES (?1, ?2, ?3)",
            params![follower_user_id, target, format_rfc3339_ms(now_epoch_ms())],
        )?;
        true
    };
    let follower_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM fabushi_follows WHERE target_username = ?1",
        params![target],
        |r| r.get(0),
    )?;
    Ok(FollowToggleResult {
        target_username: target,
        is_following,
        follower_count: follower_count.max(0) as u64,
    })
}

fn query_leaderboard(
    conn: &Connection,
    viewer_user_id: Option<i64>,
    limit: usize,
    order_by_practice: bool,
) -> rusqlite::Result<Vec<LeaderboardEntryDto>> {
    let viewer_id = viewer_user_id.unwrap_or(-1);
    let (where_clause, order_clause) = if order_by_practice {
        (
            "WHERE (p.total_practice_sessions > 0 OR p.total_practice_chants > 0)",
            "p.total_practice_minutes DESC, p.total_practice_chants DESC, p.user_id ASC",
        )
    } else {
        (
            "WHERE p.total_transfer_bytes > 0",
            "p.total_transfer_bytes DESC, p.total_practice_minutes DESC, p.user_id ASC",
        )
    };
    let sql = format!(
        r#"
        SELECT
            p.user_id, p.username, p.display_name, p.avatar_url,
            p.total_transfer_bytes, p.total_practice_sessions,
            p.total_practice_chants, p.total_practice_minutes,
            p.consecutive_days, p.locked_practice_title, p.last_practice_date,
            (SELECT COUNT(*) FROM fabushi_follows f WHERE f.target_username = p.username) AS follower_count,
            (SELECT COUNT(*) FROM fabushi_follows f WHERE f.follower_user_id = p.user_id) AS following_count,
            EXISTS(SELECT 1 FROM fabushi_follows f WHERE f.follower_user_id = ?1 AND f.target_username = p.username) AS is_following
        FROM fabushi_profiles p
        {where_clause}
        ORDER BY {order_clause}
        LIMIT ?2"#
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![viewer_id, limit as i64], |row| {
        let uid: i64 = row.get(0)?;
        let avatar_raw: String = row.get(3)?;
        let total_bytes = row.get::<_, i64>(4)?.max(0) as u64;
        Ok(LeaderboardEntryDto {
            user_id: uid,
            username: row.get(1)?,
            display_name: row.get(2)?,
            avatar: (!avatar_raw.is_empty()).then_some(avatar_raw),
            total_bytes,
            total_bytes_formatted: format_leaderboard_bytes(total_bytes),
            total_records: row.get::<_, i64>(5)?.max(0) as u64,
            total_count: row.get::<_, i64>(6)?.max(0) as u64,
            total_duration: row.get::<_, i64>(7)?.max(0) as u64,
            total_days: row.get::<_, i64>(8)?.max(0) as u64,
            latest_sutra: row.get(9)?,
            latest_record_date: row.get(10)?,
            rank: 0,
            follower_count: row.get::<_, i64>(11)?.max(0) as u64,
            following_count: row.get::<_, i64>(12)?.max(0) as u64,
            is_following: row.get::<_, i64>(13)? != 0,
            is_self: viewer_user_id == Some(uid),
        })
    })?;
    let mut out = Vec::new();
    for (idx, item) in rows.enumerate() {
        let mut entry = item?;
        entry.rank = (idx + 1) as u32;
        out.push(entry);
    }
    Ok(out)
}

pub fn get_global_leaderboard(
    conn: &Connection,
    viewer_user_id: Option<i64>,
    limit: usize,
) -> rusqlite::Result<Vec<LeaderboardEntryDto>> {
    query_leaderboard(conn, viewer_user_id, limit, false)
}

pub fn get_practice_leaderboard(
    conn: &Connection,
    viewer_user_id: Option<i64>,
    limit: usize,
) -> rusqlite::Result<Vec<LeaderboardEntryDto>> {
    query_leaderboard(conn, viewer_user_id, limit, true)
}

fn norm_activity(activity_type: &str) -> &'static str {
    if activity_type.trim() == "zen_room" {
        "zen_room"
    } else {
        "global_sending"
    }
}

pub fn upsert_online_heartbeat(
    conn: &Connection,
    user_id: i64,
    activity_type: &str,
) -> rusqlite::Result<u64> {
    let now_secs = now_epoch_secs();
    let activity = norm_activity(activity_type);
    conn.execute(
        "DELETE FROM fabushi_online_heartbeats WHERE last_seen_epoch_secs < ?1",
        params![now_secs - 120],
    )?;
    conn.execute(
        r#"
        INSERT INTO fabushi_online_heartbeats (session_key, user_id, activity_type, last_seen_epoch_secs)
        VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT(session_key) DO UPDATE SET last_seen_epoch_secs = excluded.last_seen_epoch_secs"#,
        params![format!("{user_id}:{activity}"), user_id, activity, now_secs],
    )?;
    get_online_count(conn, activity)
}

/// Returns the EXACT count of active sessions in the last 120 seconds (0 when none).
pub fn get_online_count(conn: &Connection, activity_type: &str) -> rusqlite::Result<u64> {
    let cutoff = now_epoch_secs() - 120;
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM fabushi_online_heartbeats WHERE activity_type = ?1 AND last_seen_epoch_secs >= ?2",
        params![norm_activity(activity_type), cutoff],
        |r| r.get(0),
    )?;
    Ok(count.max(0) as u64)
}

pub fn get_bootstrap_bundle_authenticated(
    conn: &Connection,
    user_id: i64,
    nodes: Vec<BroadcastNodeDto>,
) -> rusqlite::Result<BootstrapBundle> {
    let profile = get_profile(conn, user_id)?;
    Ok(BootstrapBundle {
        authenticated: true,
        profile,
        locked_practice: get_locked_practice(conn, user_id)?,
        leaderboard: get_global_leaderboard(conn, Some(user_id), 50)?,
        practice_leaderboard: get_practice_leaderboard(conn, Some(user_id), 50)?,
        practice_records: list_practice_records(conn, user_id, 50, 0)?,
        practice_stats: compute_practice_stats(conn, user_id)?,
        unlocked_achievement_ids: get_unlocked_achievements(conn, user_id)?,
        online_global_sending_count: upsert_online_heartbeat(conn, user_id, "global_sending")?,
        online_zen_room_count: get_online_count(conn, "zen_room")?,
        nodes,
        payment_plans: default_payment_plans(),
    })
}

pub fn get_bootstrap_bundle_unauthenticated(
    conn: &Connection,
    nodes: Vec<BroadcastNodeDto>,
) -> rusqlite::Result<BootstrapBundle> {
    Ok(BootstrapBundle {
        authenticated: false,
        profile: UserProfileDto::default(),
        locked_practice: None,
        leaderboard: get_global_leaderboard(conn, None, 50)?,
        practice_leaderboard: get_practice_leaderboard(conn, None, 50)?,
        practice_records: Vec::new(),
        practice_stats: PracticeStatsDto::default(),
        unlocked_achievement_ids: Vec::new(),
        online_global_sending_count: get_online_count(conn, "global_sending")?,
        online_zen_room_count: get_online_count(conn, "zen_room")?,
        nodes,
        payment_plans: default_payment_plans(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_identity(openid: &str, uname: &str, dname: &str) -> VerifiedFabushiIdentity {
        VerifiedFabushiIdentity {
            openid: openid.to_string(),
            unionid: None,
            display_name: dname.to_string(),
            username: uname.to_string(),
            avatar_url: String::new(),
            host_user_id: None,
        }
    }

    #[test]
    fn fresh_database_has_zero_fake_seed_users_and_exact_zero_online_counts() {
        let storage = MiniAppStorage::open(Path::new(":memory:")).expect("open memory storage");
        let conn = storage.conn();

        let lb = get_global_leaderboard(&conn, None, 50).expect("global lb");
        assert!(lb.is_empty(), "leaderboard must not contain fake seed users");
        let plb = get_practice_leaderboard(&conn, None, 50).expect("practice lb");
        assert!(plb.is_empty());
        assert_eq!(get_online_count(&conn, "global_sending").unwrap(), 0);
        assert_eq!(get_online_count(&conn, "zen_room").unwrap(), 0);

        let unauth = get_bootstrap_bundle_unauthenticated(&conn, Vec::new()).expect("unauth");
        assert!(!unauth.authenticated);
        assert!(!unauth.profile.authenticated);
        assert_eq!(unauth.profile.user_id, 0);
    }

    #[test]
    fn purges_legacy_fake_seed_practitioners_on_startup() {
        let conn = Connection::open_in_memory().unwrap();
        init_fabushi_tables(&conn).unwrap();
        conn.execute(
            r#"
            INSERT INTO fabushi_profiles (
                user_id, openid, username, display_name, avatar_url, bio, user_no,
                is_vip, vip_plan, is_admin, locale, total_transfer_bytes, updated_at
            ) VALUES (9000001, NULL, 'lotus_master_bj', '莲海居士', '', '', 1001, 1, 'yearly', 0, 'zh-CN', 128500000000, '2026-01-01T00:00:00.000Z')"#,
            [],
        )
        .unwrap();
        assert_eq!(get_global_leaderboard(&conn, None, 50).unwrap().len(), 1);

        // Re-running init purges the fake row cleanly.
        init_fabushi_tables(&conn).unwrap();
        assert!(get_global_leaderboard(&conn, None, 50).unwrap().is_empty());
    }

    #[test]
    fn contiguous_streak_distinguishes_gaps_from_consecutive_days() {
        let mut dates = BTreeSet::new();
        dates.insert("2026-12-08".to_string());
        dates.insert("2026-12-07".to_string());
        dates.insert("2026-12-06".to_string());
        // Gap on 2026-12-05
        dates.insert("2026-12-04".to_string());
        dates.insert("2026-12-03".to_string());
        assert_eq!(compute_contiguous_streak_days(&dates, "2026-12-08"), 3);

        // Missed both today and yesterday -> streak is 0.
        assert_eq!(compute_contiguous_streak_days(&dates, "2026-12-10"), 0);
        // Practiced yesterday, not yet today -> streak still 3.
        assert_eq!(compute_contiguous_streak_days(&dates, "2026-12-09"), 3);
    }

    #[test]
    fn verified_identity_transfer_and_idempotent_payment_fulfillment_work() {
        let storage = MiniAppStorage::open(Path::new(":memory:")).expect("open memory storage");
        let conn = storage.conn();

        let prof = upsert_verified_identity(&conn, &test_identity("oid_alice", "alice", "Alice"))
            .expect("upsert alice");
        assert!(prof.authenticated);
        assert_eq!(prof.openid, "oid_alice");
        assert!(!prof.is_vip);
        assert!(!prof.is_admin);

        // Verified transfer is idempotent by session_id.
        let sha = "a".repeat(64);
        let t1 = record_verified_transfer(
            &conn,
            prof.user_id,
            "bs_100",
            "video.mp4",
            "本机文件",
            &["ALL".into()],
            &["primary".into()],
            49_283_072,
            &sha,
        )
        .expect("record verified transfer");
        assert_eq!(t1.total_transfer_bytes, 49_283_072);
        assert_eq!(t1.total_transfer_count, 1);

        let t1_dup = record_verified_transfer(
            &conn,
            prof.user_id,
            "bs_100",
            "video.mp4",
            "本机文件",
            &["ALL".into()],
            &["primary".into()],
            49_283_072,
            &sha,
        )
        .expect("idempotent retry");
        assert_eq!(t1_dup.total_transfer_bytes, 49_283_072);
        assert_eq!(t1_dup.total_transfer_count, 1);

        // Payment order creation + idempotent fulfillment grants VIP exactly once.
        insert_payment_order(
            &conn,
            "ord_mapp_42",
            prof.user_id,
            "oid_alice",
            "vip_monthly",
            "vip",
            Some("monthly"),
            "月度会员",
            150,
            "XTR",
            &["stars".into()],
            Some("pay_tok_1"),
            now_epoch_secs() + 900,
        )
        .expect("insert order");
        assert!(!get_profile(&conn, prof.user_id).unwrap().is_vip);

        let (ord1, p1) = fulfill_verified_payment_order(
            &conn,
            "ord_mapp_42",
            prof.user_id,
            Some("stars"),
            Some(now_epoch_secs()),
        )
        .expect("fulfill order");
        assert_eq!(ord1.status, "paid");
        assert!(p1.is_vip);
        assert_eq!(p1.vip_plan, "monthly");
        let exp1 = p1.vip_expires_at.clone();

        // Replaying insert_payment_order (e.g. via Idempotency-Key retry) MUST NOT reset fulfilled=0!
        let replayed = insert_payment_order(
            &conn,
            "ord_mapp_42",
            prof.user_id,
            "oid_alice",
            "vip_monthly",
            "vip",
            Some("monthly"),
            "月度会员",
            150,
            "XTR",
            &["stars".into()],
            Some("pay_tok_1"),
            now_epoch_secs() + 900,
        )
        .expect("idempotent re-insert");
        assert!(replayed.fulfilled, "replayed order must remain fulfilled");
        assert_eq!(replayed.status, "paid");

        // Second fulfillment is a no-op (no double extension).
        let (_ord2, p2) = fulfill_verified_payment_order(
            &conn,
            "ord_mapp_42",
            prof.user_id,
            Some("stars"),
            Some(now_epoch_secs()),
        )
        .expect("idempotent fulfill");
        assert_eq!(p2.vip_expires_at, exp1);
    }
}
