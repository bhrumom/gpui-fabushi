use crate::achievements::AchievementSystem;
use crate::state::{
    LeaderboardEntryDto, LockedPractice, PracticeRecordDto, PracticeStatsDto, SubjectStatsDto,
    UserProfileDto,
};
use crate::sutras::format_leaderboard_bytes;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

const DAY_SECS: i64 = 86_400;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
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

fn format_rfc3339_ms(epoch_ms: i64) -> String {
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
    pub total_transfer_bytes: u64,
    pub total_transfer_count: u64,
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
    pub profile: UserProfileDto,
    pub locked_practice: Option<LockedPractice>,
    pub leaderboard: Vec<LeaderboardEntryDto>,
    pub practice_leaderboard: Vec<LeaderboardEntryDto>,
    pub practice_records: Vec<PracticeRecordDto>,
    pub practice_stats: PracticeStatsDto,
    pub unlocked_achievement_ids: Vec<String>,
    pub online_global_sending_count: u64,
    pub online_zen_room_count: u64,
}

type SeedRow = (i64, &'static str, &'static str, &'static str, &'static str, i64, i64, i64, i64, i64, i64);

const SEED_PRACTITIONERS: &[SeedRow] = &[
    (9_000_001, "lotus_master_bj", "莲海居士", "北京法海寺义工 · 每日精进持诵《金刚经》", "金刚经", 128_500_000_000, 2480, 142, 4260, 15800, 108),
    (9_000_002, "prajna_dharma_tw", "般若清风", "台北共修小组 · 愿十方众生同闻法音", "心经", 94_200_000_000, 1860, 96, 3120, 12400, 68),
    (9_000_003, "bodhi_sea_sg", "星海行者", "新加坡狮城禅修苑 · 全球普渡法布施", "华严经", 67_800_000_000, 1420, 84, 2540, 8900, 45),
    (9_000_004, "avalokita_jp", "东京禅心", "早课晨钟 · 一门深入", "法华经", 48_300_000_000, 980, 64, 1980, 6200, 33),
    (9_000_005, "manjushri_us", "西岸净土", "San Francisco Dharma Hub", "楞严经", 31_400_000_000, 720, 52, 1560, 4100, 24),
    (9_000_006, "samantabhadra_uk", "泰晤士法音", "伦敦菩提书院共修护持", "圆觉经", 19_600_000_000, 510, 40, 1200, 2900, 21),
    (9_000_007, "amitabha_my", "吉隆坡念佛堂", "昼夜念佛 · 随喜赞叹", "地藏经", 11_200_000_000, 310, 35, 980, 2100, 15),
    (9_000_008, "kshitigarbha_kr", "汉城华严社", "清净持戒 · 法喜充满", "维摩诘经", 4_850_000_000, 145, 21, 630, 1080, 9),
];

/// Creates all 5 `fabushi_*` SQLite tables + indexes and idempotently seeds
/// realistic global Dharma practitioners for the leaderboards.
pub fn init_fabushi_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS fabushi_profiles (
            user_id INTEGER PRIMARY KEY,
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

        CREATE TABLE IF NOT EXISTS fabushi_transfer_logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            content_title TEXT NOT NULL,
            content_kind TEXT NOT NULL,
            target_countries_json TEXT NOT NULL,
            bytes_sent INTEGER NOT NULL,
            beam_count INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_transfer_user ON fabushi_transfer_logs(user_id, created_at DESC);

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

        CREATE TABLE IF NOT EXISTS fabushi_loop_jobs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            content_title TEXT NOT NULL,
            content_kind TEXT NOT NULL,
            content_text TEXT NOT NULL DEFAULT '',
            target_countries_json TEXT NOT NULL,
            unit_bytes INTEGER NOT NULL,
            beam_count INTEGER NOT NULL DEFAULT 1,
            interval_secs INTEGER NOT NULL DEFAULT 60,
            max_rounds INTEGER NOT NULL DEFAULT 0,
            completed_rounds INTEGER NOT NULL DEFAULT 0,
            total_session_bytes INTEGER NOT NULL DEFAULT 0,
            total_session_beams INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'active',
            next_run_at_ms INTEGER NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_fabushi_loop_jobs_user_status ON fabushi_loop_jobs(user_id, status, id DESC);
        CREATE INDEX IF NOT EXISTS idx_fabushi_loop_jobs_due ON fabushi_loop_jobs(status, next_run_at_ms ASC);
        "#,
    )?;
    seed_practitioners(conn)
}

fn seed_practitioners(conn: &Connection) -> rusqlite::Result<()> {
    let now_ms = now_epoch_ms();
    let now_str = format_rfc3339_ms(now_ms);
    let today_str = format_ymd_ms(now_ms);
    let exp_str = format_rfc3339_ms(now_ms + 300 * DAY_SECS * 1_000);
    let achievements = r#"["daily_start","first_session","chant_108"]"#;

    for (idx, &(uid, uname, dname, bio, sutra, bytes, txs, sessions, mins, chants, days)) in
        SEED_PRACTITIONERS.iter().enumerate()
    {
        conn.execute(
            r#"
            INSERT OR IGNORE INTO fabushi_profiles (
                user_id, username, display_name, avatar_url, bio, user_no,
                is_vip, vip_plan, vip_expires_at, is_admin,
                locked_practice_title, locked_practice_path, locked_practice_at,
                locale, total_transfer_bytes, total_transfer_count,
                total_practice_sessions, total_practice_minutes, total_practice_chants,
                consecutive_days, last_practice_date, achievements_json, updated_at
            ) VALUES (
                ?1, ?2, ?3, '', ?4, ?5, 1, 'yearly', ?6, 0, ?7, ?8, ?9,
                'zh-CN', ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?9
            )"#,
            params![
                uid, uname, dname, bio, 1001 + idx as i64, exp_str, sutra,
                format!("sutra:{sutra}"), now_str, bytes, txs, sessions, mins, chants, days,
                today_str, achievements,
            ],
        )?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM fabushi_practice_records WHERE user_id = ?1",
            params![uid],
            |r| r.get(0),
        )?;
        if count == 0 {
            conn.execute(
                r#"
                INSERT INTO fabushi_practice_records (
                    user_id, sutra_name, sutra_source, duration_minutes, chant_count,
                    record_date, local_time, is_manual, notes, start_time, end_time, created_at
                ) VALUES (?1, ?2, 'auto', ?3, ?4, ?5, '06:30', 0, '每日清晨精进共修', ?6, ?6, ?6)"#,
                params![uid, sutra, mins, chants, today_str, now_str],
            )?;
        }
    }
    Ok(())
}

/// Ensures a `fabushi_profiles` row exists for the authenticated user and syncs identity fields.
pub fn ensure_profile(
    conn: &Connection,
    user_id: i64,
    username: &str,
    display_name: &str,
    avatar_url: &str,
    is_admin: bool,
) -> rusqlite::Result<UserProfileDto> {
    let clean_username = match username.trim() {
        "" => format!("user_{user_id}"),
        s => s.to_string(),
    };
    let clean_display = match display_name.trim() {
        "" => clean_username.clone(),
        s => s.to_string(),
    };
    let now_str = format_rfc3339_ms(now_epoch_ms());
    let user_no = 10_000 + (user_id.abs() % 900_000);

    conn.execute(
        r#"
        INSERT OR IGNORE INTO fabushi_profiles (
            user_id, username, display_name, avatar_url, bio, user_no,
            is_vip, vip_plan, vip_expires_at, is_admin, locale, updated_at
        ) VALUES (?1, ?2, ?3, ?4, '', ?5, 0, 'free', NULL, ?6, 'zh-CN', ?7)"#,
        params![user_id, clean_username, clean_display, avatar_url, user_no, is_admin as i64, now_str],
    )?;
    conn.execute(
        r#"
        UPDATE fabushi_profiles
        SET username = CASE WHEN ?2 != '' THEN ?2 ELSE username END,
            display_name = CASE WHEN display_name = '' OR display_name = username THEN ?3 ELSE display_name END,
            avatar_url = CASE WHEN ?4 != '' THEN ?4 ELSE avatar_url END,
            is_admin = CASE WHEN ?5 = 1 THEN 1 ELSE is_admin END,
            updated_at = ?6
        WHERE user_id = ?1"#,
        params![user_id, clean_username, clean_display, avatar_url, is_admin as i64, now_str],
    )?;
    get_profile(conn, user_id)
}

fn ensure_profile_row(conn: &Connection, user_id: i64) -> rusqlite::Result<()> {
    let now_str = format_rfc3339_ms(now_epoch_ms());
    let user_no = 10_000 + (user_id.abs() % 900_000);
    conn.execute(
        r#"
        INSERT OR IGNORE INTO fabushi_profiles (
            user_id, username, display_name, avatar_url, bio, user_no,
            is_vip, vip_plan, vip_expires_at, is_admin, locale, updated_at
        ) VALUES (?1, ?2, ?2, '', '', ?3, 0, 'free', NULL, 0, 'zh-CN', ?4)"#,
        params![user_id, format!("user_{user_id}"), user_no, now_str],
    )?;
    Ok(())
}

pub fn get_profile(conn: &Connection, user_id: i64) -> rusqlite::Result<UserProfileDto> {
    ensure_profile_row(conn, user_id)?;
    conn.query_row(
        r#"
        SELECT user_id, username, display_name, avatar_url, bio, user_no,
               is_vip, vip_plan, vip_expires_at, is_admin, locale,
               total_transfer_bytes, total_transfer_count,
               total_practice_sessions, total_practice_minutes, total_practice_chants,
               consecutive_days, locked_practice_title
        FROM fabushi_profiles WHERE user_id = ?1"#,
        params![user_id],
        |row| {
            Ok(UserProfileDto {
                user_id: row.get(0)?,
                username: row.get(1)?,
                display_name: row.get(2)?,
                avatar_url: row.get(3)?,
                bio: row.get(4)?,
                user_no: row.get(5)?,
                is_vip: row.get::<_, i64>(6)? != 0,
                vip_plan: row.get(7)?,
                vip_expires_at: row.get(8)?,
                is_admin: row.get::<_, i64>(9)? != 0,
                locale: row.get(10)?,
                total_transfer_bytes: row.get::<_, i64>(11)?.max(0) as u64,
                total_transfer_count: row.get::<_, i64>(12)?.max(0) as u64,
                total_practice_sessions: row.get::<_, i64>(13)?.max(0) as u64,
                total_practice_minutes: row.get::<_, i64>(14)?.max(0) as u64,
                total_practice_chants: row.get::<_, i64>(15)?.max(0) as u64,
                consecutive_days: row.get::<_, i64>(16)?.max(0) as u64,
                locked_practice_title: row.get(17)?,
            })
        },
    )
}

pub fn get_locked_practice(conn: &Connection, user_id: i64) -> rusqlite::Result<Option<LockedPractice>> {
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
    Ok(json_str.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
}

pub fn update_profile(
    conn: &Connection,
    user_id: i64,
    display_name: Option<&str>,
    bio: Option<&str>,
    locked_practice: Option<&LockedPractice>,
    locale: Option<&str>,
) -> rusqlite::Result<(UserProfileDto, Option<LockedPractice>)> {
    ensure_profile_row(conn, user_id)?;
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
        let clean_loc = if loc.trim().to_ascii_lowercase().starts_with("en") { "en" } else { "zh-CN" };
        conn.execute(
            "UPDATE fabushi_profiles SET locale = ?2, updated_at = ?3 WHERE user_id = ?1",
            params![user_id, clean_loc, now_str],
        )?;
    }
    if let Some(lp) = locked_practice {
        // Enforce 一门深入 permanent lock: only set if not already locked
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

pub fn activate_membership(
    conn: &Connection,
    user_id: i64,
    plan: &str,
) -> rusqlite::Result<UserProfileDto> {
    ensure_profile_row(conn, user_id)?;
    let (norm_plan, days) = match plan.trim().to_ascii_lowercase().as_str() {
        "monthly" => ("monthly", 30_i64),
        "quarterly" => ("quarterly", 90_i64),
        _ => ("yearly", 365_i64),
    };
    let now_ms = now_epoch_ms();
    let expires_at = format_rfc3339_ms(now_ms + days * DAY_SECS * 1_000);
    let now_str = format_rfc3339_ms(now_ms);
    conn.execute(
        "UPDATE fabushi_profiles SET is_vip = 1, vip_plan = ?2, vip_expires_at = ?3, updated_at = ?4 WHERE user_id = ?1",
        params![user_id, norm_plan, expires_at, now_str],
    )?;
    get_profile(conn, user_id)
}

pub fn record_transfer(
    conn: &Connection,
    user_id: i64,
    content_title: &str,
    content_kind: &str,
    target_countries: &[String],
    bytes_sent: u64,
    beam_count: u32,
) -> rusqlite::Result<TransferRecordResult> {
    ensure_profile_row(conn, user_id)?;
    let now_str = format_rfc3339_ms(now_epoch_ms());
    let targets_json = serde_json::to_string(target_countries).unwrap_or_else(|_| "[\"ALL\"]".to_string());
    let safe_bytes = bytes_sent.min(i64::MAX as u64) as i64;
    conn.execute(
        r#"
        INSERT INTO fabushi_transfer_logs (
            user_id, content_title, content_kind, target_countries_json, bytes_sent, beam_count, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"#,
        params![user_id, content_title, content_kind, targets_json, safe_bytes, beam_count as i64, now_str],
    )?;
    conn.execute(
        r#"
        UPDATE fabushi_profiles
        SET total_transfer_bytes = total_transfer_bytes + ?2,
            total_transfer_count = total_transfer_count + 1,
            updated_at = ?3
        WHERE user_id = ?1"#,
        params![user_id, safe_bytes, now_str],
    )?;
    let profile = get_profile(conn, user_id)?;
    let leaderboard = get_global_leaderboard(conn, user_id, 50)?;
    Ok(TransferRecordResult {
        total_transfer_bytes: profile.total_transfer_bytes,
        total_transfer_count: profile.total_transfer_count,
        leaderboard,
    })
}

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
    ensure_profile_row(conn, user_id)?;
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
            user_id, sutra, duration_minutes as i64, chant_count as i64,
            record_date, local_time, clean_notes, start_iso, end_iso, now_str,
        ],
    )?;
    let record_id = conn.last_insert_rowid();

    let (prev_last_date, prev_streak, prev_sessions, prev_mins, prev_chants, prev_ach_json): (
        Option<String>, i64, i64, i64, i64, String,
    ) = conn.query_row(
        r#"
        SELECT last_practice_date, consecutive_days, total_practice_sessions,
               total_practice_minutes, total_practice_chants, achievements_json
        FROM fabushi_profiles WHERE user_id = ?1"#,
        params![user_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )?;

    let yesterday_str = format_ymd_ms(now_ms - DAY_SECS * 1_000);
    let new_streak = match prev_last_date.as_deref() {
        Some(d) if d == record_date => prev_streak.max(1),
        Some(d) if d == yesterday_str => prev_streak + 1,
        _ => 1,
    };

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
    let _ = ach_sys.on_session_end((duration_minutes as u64) * 60, chant_count as u64, sutra, now_ms as f64);
    let unlocked_ids = ach_sys.unlocked_list();
    let ach_json = serde_json::to_string(&unlocked_ids).unwrap_or_else(|_| "[]".to_string());

    conn.execute(
        r#"
        UPDATE fabushi_profiles
        SET total_practice_sessions = total_practice_sessions + 1,
            total_practice_minutes = total_practice_minutes + ?2,
            total_practice_chants = total_practice_chants + ?3,
            consecutive_days = ?4, last_practice_date = ?5,
            achievements_json = ?6, updated_at = ?7
        WHERE user_id = ?1"#,
        params![user_id, duration_minutes as i64, chant_count as i64, new_streak, record_date, ach_json, now_str],
    )?;

    let record = get_practice_record_by_id(conn, user_id, record_id)?.expect("inserted record exists");
    Ok(PracticeSaveResult {
        record,
        practice_stats: compute_practice_stats(conn, user_id)?,
        profile: get_profile(conn, user_id)?,
        unlocked_achievement_ids: unlocked_ids,
    })
}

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
    ensure_profile_row(conn, user_id)?;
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
        params![user_id, sutra_name.trim(), duration_minutes as i64, chant_count as i64, date_val, time_val, clean_notes, now_str],
    )?;
    let record_id = conn.last_insert_rowid();
    recompute_profile_practice_totals(conn, user_id)?;
    let record = get_practice_record_by_id(conn, user_id, record_id)?.expect("created record exists");
    Ok((record, compute_practice_stats(conn, user_id)?))
}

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
        params![record_id, user_id, sutra_name.trim(), chant_count as i64, duration_minutes as i64, record_date.trim(), local_time.trim(), clean_notes],
    )?;
    if updated == 0 {
        return Ok(None);
    }
    recompute_profile_practice_totals(conn, user_id)?;
    let record = get_practice_record_by_id(conn, user_id, record_id)?;
    let stats = compute_practice_stats(conn, user_id)?;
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
    recompute_profile_practice_totals(conn, user_id)?;
    Ok((deleted > 0, compute_practice_stats(conn, user_id)?))
}

fn recompute_profile_practice_totals(conn: &Connection, user_id: i64) -> rusqlite::Result<()> {
    let (sessions, mins, chants): (i64, i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(duration_minutes), 0), COALESCE(SUM(chant_count), 0) FROM fabushi_practice_records WHERE user_id = ?1",
        params![user_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    conn.execute(
        "UPDATE fabushi_profiles SET total_practice_sessions = ?2, total_practice_minutes = ?3, total_practice_chants = ?4, updated_at = ?5 WHERE user_id = ?1",
        params![user_id, sessions, mins, chants, format_rfc3339_ms(now_epoch_ms())],
    )?;
    Ok(())
}

const PRACTICE_RECORD_COLS: &str = "id, sutra_name, sutra_source, duration_minutes, chant_count, record_date, local_time, is_manual, notes, start_time, end_time, created_at";

fn get_practice_record_by_id(conn: &Connection, user_id: i64, record_id: i64) -> rusqlite::Result<Option<PracticeRecordDto>> {
    let sql = format!("SELECT {PRACTICE_RECORD_COLS} FROM fabushi_practice_records WHERE id = ?1 AND user_id = ?2");
    conn.query_row(&sql, params![record_id, user_id], row_to_practice_record).optional()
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
    let rows = stmt.query_map(params![user_id, limit as i64, offset as i64], row_to_practice_record)?;
    rows.collect()
}

pub fn compute_practice_stats(conn: &Connection, user_id: i64) -> rusqlite::Result<PracticeStatsDto> {
    let today_str = format_ymd_ms(now_epoch_ms());
    let records = list_practice_records(conn, user_id, 500, 0)?;

    let (mut today_sutra, mut today_count, mut today_duration) = (None, 0_u64, 0_u64);
    let (mut total_count, mut total_duration) = (0_u64, 0_u64);
    let mut unique_days: BTreeSet<String> = BTreeSet::new();
    let mut by_subj: HashMap<String, (u64, u64, BTreeSet<String>)> = HashMap::new();

    for r in &records {
        total_count += r.chant_count as u64;
        total_duration += r.duration_minutes as u64;
        unique_days.insert(r.record_date.clone());
        if r.record_date == today_str {
            if today_sutra.is_none() {
                today_sutra = Some(r.sutra_name.clone());
            }
            today_count += r.chant_count as u64;
            today_duration += r.duration_minutes as u64;
        }
        let entry = by_subj.entry(r.sutra_name.clone()).or_default();
        entry.0 += r.chant_count as u64;
        entry.1 += r.duration_minutes as u64;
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
    by_subject.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.sutra_name.cmp(&b.sutra_name)));

    let consecutive_days = conn
        .query_row("SELECT consecutive_days FROM fabushi_profiles WHERE user_id = ?1", params![user_id], |r| r.get::<_, i64>(0))
        .optional()?
        .unwrap_or(0)
        .max(0) as u64;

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

pub fn toggle_follow(conn: &Connection, follower_user_id: i64, target_username: &str) -> rusqlite::Result<FollowToggleResult> {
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
    viewer_user_id: i64,
    limit: usize,
    order_by_practice: bool,
) -> rusqlite::Result<Vec<LeaderboardEntryDto>> {
    let order_clause = if order_by_practice {
        "p.total_practice_minutes DESC, p.total_practice_chants DESC, p.user_id ASC"
    } else {
        "p.total_transfer_bytes DESC, p.total_practice_minutes DESC, p.user_id ASC"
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
        ORDER BY {order_clause}
        LIMIT ?2"#
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![viewer_user_id, limit as i64], |row| {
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
            is_self: uid == viewer_user_id,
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

pub fn get_global_leaderboard(conn: &Connection, viewer_user_id: i64, limit: usize) -> rusqlite::Result<Vec<LeaderboardEntryDto>> {
    query_leaderboard(conn, viewer_user_id, limit, false)
}

pub fn get_practice_leaderboard(conn: &Connection, viewer_user_id: i64, limit: usize) -> rusqlite::Result<Vec<LeaderboardEntryDto>> {
    query_leaderboard(conn, viewer_user_id, limit, true)
}

fn norm_activity(activity_type: &str) -> &'static str {
    if activity_type.trim() == "zen_room" { "zen_room" } else { "global_sending" }
}

pub fn upsert_online_heartbeat(conn: &Connection, user_id: i64, activity_type: &str) -> rusqlite::Result<u64> {
    let now_secs = now_epoch_ms().div_euclid(1_000);
    let activity = norm_activity(activity_type);
    conn.execute("DELETE FROM fabushi_online_heartbeats WHERE last_seen_epoch_secs < ?1", params![now_secs - 120])?;
    conn.execute(
        r#"
        INSERT INTO fabushi_online_heartbeats (session_key, user_id, activity_type, last_seen_epoch_secs)
        VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT(session_key) DO UPDATE SET last_seen_epoch_secs = excluded.last_seen_epoch_secs"#,
        params![format!("{user_id}:{activity}"), user_id, activity, now_secs],
    )?;
    get_online_count(conn, activity)
}

pub fn get_online_count(conn: &Connection, activity_type: &str) -> rusqlite::Result<u64> {
    let cutoff = now_epoch_ms().div_euclid(1_000) - 120;
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM fabushi_online_heartbeats WHERE activity_type = ?1 AND last_seen_epoch_secs >= ?2",
        params![norm_activity(activity_type), cutoff],
        |r| r.get(0),
    )?;
    Ok((count.max(0) as u64).max(1))
}

pub fn get_bootstrap_bundle(
    conn: &Connection,
    user_id: i64,
    username: &str,
    display_name: &str,
    avatar_url: &str,
    is_admin: bool,
) -> rusqlite::Result<BootstrapBundle> {
    Ok(BootstrapBundle {
        profile: ensure_profile(conn, user_id, username, display_name, avatar_url, is_admin)?,
        locked_practice: get_locked_practice(conn, user_id)?,
        leaderboard: get_global_leaderboard(conn, user_id, 50)?,
        practice_leaderboard: get_practice_leaderboard(conn, user_id, 50)?,
        practice_records: list_practice_records(conn, user_id, 50, 0)?,
        practice_stats: compute_practice_stats(conn, user_id)?,
        unlocked_achievement_ids: get_unlocked_achievements(conn, user_id)?,
        online_global_sending_count: upsert_online_heartbeat(conn, user_id, "global_sending")?,
        online_zen_room_count: get_online_count(conn, "zen_room")?,
    })
}

const MAX_STORED_LOOP_CONTENT_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DharmaLoopJobDto {
    pub id: i64,
    pub user_id: i64,
    pub content_title: String,
    pub content_kind: String,
    pub target_countries: Vec<String>,
    pub unit_bytes: u64,
    pub beam_count: u32,
    pub interval_secs: u64,
    pub max_rounds: u64,
    pub completed_rounds: u64,
    pub total_session_bytes: u64,
    pub total_session_beams: u64,
    pub status: String,
    pub next_run_at_ms: i64,
    pub created_at: String,
    pub updated_at: String,
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn row_to_dharma_loop_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<DharmaLoopJobDto> {
    let targets_raw: String = row.get(4)?;
    let target_countries: Vec<String> = serde_json::from_str(&targets_raw)
        .ok()
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| vec!["ALL".to_string()]);
    Ok(DharmaLoopJobDto {
        id: row.get(0)?,
        user_id: row.get(1)?,
        content_title: row.get(2)?,
        content_kind: row.get(3)?,
        target_countries,
        unit_bytes: row.get::<_, i64>(5)?.max(0) as u64,
        beam_count: row.get::<_, i64>(6)?.max(1) as u32,
        interval_secs: row.get::<_, i64>(7)?.clamp(5, 86_400) as u64,
        max_rounds: row.get::<_, i64>(8)?.max(0) as u64,
        completed_rounds: row.get::<_, i64>(9)?.max(0) as u64,
        total_session_bytes: row.get::<_, i64>(10)?.max(0) as u64,
        total_session_beams: row.get::<_, i64>(11)?.max(0) as u64,
        status: row.get(12)?,
        next_run_at_ms: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

const LOOP_JOB_SELECT_COLS: &str = "id, user_id, content_title, content_kind, target_countries_json, unit_bytes, beam_count, interval_secs, max_rounds, completed_rounds, total_session_bytes, total_session_beams, status, next_run_at_ms, created_at, updated_at";

/// Persists a new background Dharma loop job after round 1 has executed.
/// Any previous active loop job for `user_id` is marked `stopped` cleanly.
#[allow(clippy::too_many_arguments)]
pub fn start_dharma_loop_job(
    conn: &Connection,
    user_id: i64,
    content_title: &str,
    content_kind: &str,
    content_text: &str,
    target_countries: &[String],
    unit_bytes: u64,
    beam_count: u32,
    interval_secs: u64,
    max_rounds: u64,
    initial_bytes: u64,
    initial_beams: u32,
) -> rusqlite::Result<DharmaLoopJobDto> {
    let now_ms = now_epoch_ms();
    let now_str = format_rfc3339_ms(now_ms);
    let clean_interval = interval_secs.clamp(5, 86_400);
    let targets = if target_countries.is_empty() {
        vec!["ALL".to_string()]
    } else {
        target_countries.to_vec()
    };
    let targets_json = serde_json::to_string(&targets).unwrap_or_else(|_| r#"["ALL"]"#.to_string());
    let stored_text = truncate_utf8_bytes(content_text, MAX_STORED_LOOP_CONTENT_BYTES);
    let status = if max_rounds == 1 { "completed" } else { "active" };
    let next_run_at_ms = now_ms.saturating_add((clean_interval as i64).saturating_mul(1_000));

    conn.execute(
        "UPDATE fabushi_loop_jobs SET status = 'stopped', updated_at = ?2 WHERE user_id = ?1 AND status = 'active'",
        params![user_id, now_str],
    )?;

    conn.execute(
        r#"
        INSERT INTO fabushi_loop_jobs (
            user_id, content_title, content_kind, content_text, target_countries_json,
            unit_bytes, beam_count, interval_secs, max_rounds, completed_rounds,
            total_session_bytes, total_session_beams, status, next_run_at_ms, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, ?12, ?13, ?14, ?14)"#,
        params![
            user_id,
            content_title.trim(),
            content_kind.trim(),
            stored_text,
            targets_json,
            unit_bytes.max(256) as i64,
            beam_count.max(1) as i64,
            clean_interval as i64,
            max_rounds as i64,
            initial_bytes as i64,
            initial_beams as i64,
            status,
            next_run_at_ms,
            now_str,
        ],
    )?;

    let job_id = conn.last_insert_rowid();
    let sql = format!("SELECT {LOOP_JOB_SELECT_COLS} FROM fabushi_loop_jobs WHERE id = ?1");
    conn.query_row(&sql, params![job_id], row_to_dharma_loop_job)
}

pub fn get_active_dharma_loop_job(
    conn: &Connection,
    user_id: i64,
) -> rusqlite::Result<Option<DharmaLoopJobDto>> {
    let sql = format!(
        "SELECT {LOOP_JOB_SELECT_COLS} FROM fabushi_loop_jobs WHERE user_id = ?1 AND status = 'active' ORDER BY id DESC LIMIT 1"
    );
    conn.query_row(&sql, params![user_id], row_to_dharma_loop_job)
        .optional()
}

pub fn stop_active_dharma_loop_jobs(
    conn: &Connection,
    user_id: i64,
) -> rusqlite::Result<Option<DharmaLoopJobDto>> {
    let Some(mut active) = get_active_dharma_loop_job(conn, user_id)? else {
        return Ok(None);
    };
    let now_str = format_rfc3339_ms(now_epoch_ms());
    conn.execute(
        "UPDATE fabushi_loop_jobs SET status = 'stopped', updated_at = ?2 WHERE user_id = ?1 AND status = 'active'",
        params![user_id, now_str],
    )?;
    active.status = "stopped".to_string();
    active.updated_at = now_str;
    Ok(Some(active))
}

pub fn list_due_dharma_loop_jobs(
    conn: &Connection,
    now_ms: i64,
    limit: usize,
) -> rusqlite::Result<Vec<DharmaLoopJobDto>> {
    let sql = format!(
        "SELECT {LOOP_JOB_SELECT_COLS} FROM fabushi_loop_jobs WHERE status = 'active' AND next_run_at_ms <= ?1 ORDER BY next_run_at_ms ASC LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![now_ms, limit.clamp(1, 200) as i64], row_to_dharma_loop_job)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

pub fn next_active_loop_due_ms(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT MIN(next_run_at_ms) FROM fabushi_loop_jobs WHERE status = 'active'",
        [],
        |r| r.get::<_, Option<i64>>(0),
    )
}

/// Executes one scheduled round for an active loop job, recording the transfer into SQLite and
/// returning `(updated_job, transfer_result, just_completed)`.
pub fn advance_dharma_loop_job_round(
    conn: &Connection,
    job_id: i64,
) -> rusqlite::Result<Option<(DharmaLoopJobDto, TransferRecordResult, bool)>> {
    let sql = format!(
        "SELECT {LOOP_JOB_SELECT_COLS} FROM fabushi_loop_jobs WHERE id = ?1 AND status = 'active'"
    );
    let Some(mut job) = conn
        .query_row(&sql, params![job_id], row_to_dharma_loop_job)
        .optional()?
    else {
        return Ok(None);
    };

    let beams = job.beam_count.max(1);
    let bytes = job.unit_bytes.saturating_mul(u64::from(beams)).max(1024);
    let transfer = record_transfer(
        conn,
        job.user_id,
        &job.content_title,
        &job.content_kind,
        &job.target_countries,
        bytes,
        beams,
    )?;

    let now_ms = now_epoch_ms();
    let now_str = format_rfc3339_ms(now_ms);
    let next_rounds = job.completed_rounds.saturating_add(1);
    let next_total_bytes = job.total_session_bytes.saturating_add(bytes);
    let next_total_beams = job.total_session_beams.saturating_add(u64::from(beams));
    let just_completed = job.max_rounds > 0 && next_rounds >= job.max_rounds;
    let next_status = if just_completed { "completed" } else { "active" };
    let next_due_ms = now_ms.saturating_add((job.interval_secs as i64).saturating_mul(1_000));

    conn.execute(
        r#"
        UPDATE fabushi_loop_jobs
        SET completed_rounds = ?2,
            total_session_bytes = ?3,
            total_session_beams = ?4,
            status = ?5,
            next_run_at_ms = ?6,
            updated_at = ?7
        WHERE id = ?1"#,
        params![
            job.id,
            next_rounds as i64,
            next_total_bytes as i64,
            next_total_beams as i64,
            next_status,
            next_due_ms,
            now_str,
        ],
    )?;

    job.completed_rounds = next_rounds;
    job.total_session_bytes = next_total_bytes;
    job.total_session_beams = next_total_beams;
    job.status = next_status.to_string();
    job.next_run_at_ms = next_due_ms;
    job.updated_at = now_str;
    Ok(Some((job, transfer, just_completed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_schema_crud_leaderboard_and_follows_work() {
        let conn = Connection::open_in_memory().expect("open in-memory sqlite");
        init_fabushi_tables(&conn).expect("init tables");
        init_fabushi_tables(&conn).expect("re-init idempotent");

        let bundle = get_bootstrap_bundle(&conn, 100_001, "alice", "Alice", "", false).expect("bootstrap bundle");
        assert_eq!(bundle.profile.username, "alice");
        assert!(bundle.leaderboard.len() >= 8);
        assert_eq!(bundle.leaderboard[0].rank, 1);
        assert_eq!(bundle.leaderboard[0].username, "lotus_master_bj");

        let lp = LockedPractice {
            title: "金刚经".into(),
            category: "般若部".into(),
            file_path: "sutra:diamond_sutra".into(),
            selected_at_ms: 1000,
            is_locked: true,
        };
        let (prof, locked) = update_profile(&conn, 100_001, Some("慧明"), Some("精进修行"), Some(&lp), Some("zh-CN"))
            .expect("update profile");
        assert_eq!(prof.display_name, "慧明");
        assert_eq!(locked.as_ref().unwrap().title, "金刚经");
        assert!(locked.as_ref().unwrap().selected_at_ms > 0);

        let lp2 = LockedPractice {
            title: "心经".into(),
            category: "般若部".into(),
            file_path: "sutra:heart_sutra".into(),
            selected_at_ms: 2000,
            is_locked: true,
        };
        let (_, locked2) = update_profile(&conn, 100_001, None, None, Some(&lp2), None).expect("lock stays");
        assert_eq!(locked2.unwrap().title, "金刚经");

        let tx = record_transfer(&conn, 100_001, "心经", "佛典经文", &["CN".into(), "JP".into()], 2_500_000, 2)
            .expect("record transfer");
        assert_eq!(tx.total_transfer_bytes, 2_500_000);
        assert_eq!(tx.total_transfer_count, 1);

        let saved = record_practice_session(&conn, 100_001, "金刚经", 35, 108, Some(1000), Some(2000), Some("清净心"))
            .expect("save practice session");
        assert!(saved.unlocked_achievement_ids.contains(&"first_session".to_string()));
        assert!(saved.unlocked_achievement_ids.contains(&"chant_108".to_string()));

        let (manual, stats) = create_manual_practice_record(&conn, 100_001, "心经", 10, 15, "2026-11-16", "08:00", Some("补录早课"))
            .expect("create manual");
        assert_eq!(stats.total_records, 2);
        assert_eq!(stats.total_count, 118);

        let updated = update_practice_record(&conn, 100_001, manual.id, "心经", 20, 25, "2026-11-16", "08:30", Some("更新心得"))
            .expect("update manual")
            .unwrap();
        assert_eq!(updated.0.chant_count, 20);
        assert_eq!(updated.1.total_count, 128);

        let (deleted, stats_after) = delete_practice_record(&conn, 100_001, manual.id).expect("delete manual");
        assert!(deleted);
        assert_eq!(stats_after.total_records, 1);

        let f1 = toggle_follow(&conn, 100_001, "lotus_master_bj").expect("follow");
        assert!(f1.is_following);
        assert_eq!(f1.follower_count, 1);
        let f2 = toggle_follow(&conn, 100_001, "lotus_master_bj").expect("unfollow");
        assert!(!f2.is_following);
        assert_eq!(f2.follower_count, 0);

        let vip_prof = activate_membership(&conn, 100_001, "yearly").expect("activate vip");
        assert!(vip_prof.is_vip);
        assert_eq!(vip_prof.vip_plan, "yearly");
        assert!(vip_prof.vip_expires_at.is_some());

        let online = upsert_online_heartbeat(&conn, 100_001, "zen_room").expect("heartbeat");
        assert!(online >= 1);

        let fresh_tx = record_transfer(&conn, 200_002, "金刚经", "佛典经文", &["US".into()], 4096, 1)
            .expect("direct transfer for fresh user");
        assert_eq!(fresh_tx.total_transfer_bytes, 4096);
        let fresh_vip = activate_membership(&conn, 200_003, "monthly").expect("direct vip");
        assert!(fresh_vip.is_vip);
    }

    #[test]
    fn dharma_loop_jobs_persist_advance_auto_complete_and_stop() {
        let conn = Connection::open_in_memory().expect("open in-memory sqlite");
        init_fabushi_tables(&conn).expect("init tables");
        ensure_profile(&conn, 300_001, "sutra_runner", "Sutra Runner", "", false).expect("profile");

        let job = start_dharma_loop_job(
            &conn,
            300_001,
            "僧伽吒经",
            "佛典经文",
            "如是我闻。一时婆伽婆住王舍城灵鹫山中。",
            &["CN".into(), "JP".into()],
            2048,
            2,
            10,
            3,
            4096,
            2,
        )
        .expect("start loop job");
        assert_eq!(job.status, "active");
        assert_eq!(job.completed_rounds, 1);
        assert_eq!(job.max_rounds, 3);
        assert_eq!(job.interval_secs, 10);

        let active = get_active_dharma_loop_job(&conn, 300_001)
            .expect("get active")
            .expect("active loop");
        assert_eq!(active.id, job.id);
        assert!(next_active_loop_due_ms(&conn).expect("next due").is_some());

        // Not due yet at 0, due in future
        assert!(list_due_dharma_loop_jobs(&conn, 0, 10).unwrap().is_empty());
        let due = list_due_dharma_loop_jobs(&conn, job.next_run_at_ms + 1, 10).unwrap();
        assert_eq!(due.len(), 1);

        // Round 2 -> still active
        let (j2, tr2, done2) = advance_dharma_loop_job_round(&conn, job.id)
            .expect("round 2")
            .expect("active");
        assert!(!done2);
        assert_eq!(j2.status, "active");
        assert_eq!(j2.completed_rounds, 2);
        assert_eq!(tr2.total_transfer_count, 1);

        // Round 3 -> auto-completes at max_rounds=3
        let (j3, _tr3, done3) = advance_dharma_loop_job_round(&conn, job.id)
            .expect("round 3")
            .expect("active");
        assert!(done3);
        assert_eq!(j3.status, "completed");
        assert_eq!(j3.completed_rounds, 3);
        assert!(get_active_dharma_loop_job(&conn, 300_001).unwrap().is_none());

        // Unlimited loop job stops cleanly
        let unlimited = start_dharma_loop_job(
            &conn,
            300_001,
            "僧伽吒经",
            "佛典经文",
            "如是我闻",
            &["ALL".into()],
            1024,
            5,
            30,
            0,
            5120,
            5,
        )
        .expect("start unlimited");
        let stopped = stop_active_dharma_loop_jobs(&conn, 300_001)
            .expect("stop")
            .expect("was active");
        assert_eq!(stopped.id, unlimited.id);
        assert_eq!(stopped.status, "stopped");
        assert!(get_active_dharma_loop_job(&conn, 300_001).unwrap().is_none());
    }

    #[test]
    fn parse_rfc3339_enforces_calendar_bounds_digits_and_tz_offsets() {
        let leap = parse_rfc3339_ms("2024-02-29T23:59:59.5Z").expect("valid leap day");
        assert_eq!(format_rfc3339_ms(leap), "2024-02-29T23:59:59.500Z");
        let utc_midnight = parse_rfc3339_ms("2026-12-05T00:00:00Z").unwrap();
        let tz_plus_8 = parse_rfc3339_ms("2026-12-05T08:00:00+08:00").unwrap();
        assert_eq!(utc_midnight, tz_plus_8);

        assert!(parse_rfc3339_ms("-001-01-01T-1:-2:-3Z").is_none());
        assert!(parse_rfc3339_ms("2026-01-01T00:00:00+99:99").is_none());
        assert!(parse_rfc3339_ms("2026-01-01T00:00:00+24:00").is_none());
        assert!(parse_rfc3339_ms("2026-01-01T00:00:00+00:60").is_none());
        assert!(parse_rfc3339_ms("2026-02-31T00:00:00Z").is_none());
        assert!(parse_rfc3339_ms("2025-02-29T00:00:00Z").is_none());
        assert!(parse_rfc3339_ms("2026-04-31T00:00:00Z").is_none());
    }
}
