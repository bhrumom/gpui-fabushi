use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Tier classification matching `AchievementTier` in `achievement_system.dart`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AchievementTier {
    Bronze,
    Silver,
    Gold,
    Platinum,
    Legendary,
}

impl AchievementTier {
    pub fn color_hex(self) -> &'static str {
        match self {
            Self::Bronze => "#CD7F32",
            Self::Silver => "#C0C0C0",
            Self::Gold => "#FFD700",
            Self::Platinum => "#E5E4E2",
            Self::Legendary => "#9400D3",
        }
    }

    pub fn name_zh(self) -> &'static str {
        match self {
            Self::Bronze => "铜",
            Self::Silver => "银",
            Self::Gold => "金",
            Self::Platinum => "白金",
            Self::Legendary => "传说",
        }
    }
}

/// Visual celebration style matching `AchievementAnimation` in `achievement_system.dart`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AchievementAnimation {
    Sunrise,
    Sparkle,
    Flame,
    StarBurst,
    Diamond,
    Trophy,
    Crown,
    MoonGlow,
    Pulse,
    Hourglass,
    ClockChime,
    Mala,
    Target,
    Medal,
    GoldMedal,
    Cosmic,
}

/// Achievement badge definition and unlock metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Achievement {
    pub id: String,
    pub title: String,
    pub title_en: String,
    pub description: String,
    pub description_en: String,
    pub icon: String,
    pub tier: AchievementTier,
    pub tier_color: String,
    pub tier_name: String,
    pub animation: AchievementAnimation,
    pub unlocked: bool,
    pub unlocked_at_ms: Option<f64>,
}

type Def = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    AchievementTier,
    AchievementAnimation,
);

use AchievementAnimation as Anim;
use AchievementTier as Tier;

const CATALOG: &[Def] = &[
    ("daily_start", "今日已开启修行", "Daily Practice Begun", "迈出修行的第一步", "Took the first step of today's practice", "🌅", Tier::Bronze, Anim::Sunrise),
    ("first_session", "初心不改", "Beginner's Mind", "完成首次修行", "Completed your first Zen practice session", "✨", Tier::Gold, Anim::Sparkle),
    ("streak_3", "三日精进", "3-Day Diligence", "连续修行3天", "Practiced for 3 consecutive days", "🔥", Tier::Bronze, Anim::Flame),
    ("streak_7", "七日不辍", "7-Day Steadfastness", "连续修行7天", "Practiced for 7 consecutive days", "🌟", Tier::Silver, Anim::StarBurst),
    ("streak_21", "习惯养成", "21-Day Habit", "连续修行21天", "Practiced for 21 consecutive days", "💎", Tier::Gold, Anim::Diamond),
    ("streak_30", "一月精修", "30-Day Mastery", "连续修行30天", "Practiced for 30 consecutive days", "🏆", Tier::Platinum, Anim::Trophy),
    ("streak_100", "百日筑基", "100-Day Foundation", "连续修行100天", "Practiced for 100 consecutive days", "👑", Tier::Legendary, Anim::Crown),
    ("midnight_practice", "子时修行", "Midnight Vigil", "在子时开始修行", "Began practice during the midnight watch (23:00-01:00)", "🌙", Tier::Silver, Anim::MoonGlow),
    ("morning_practice", "清晨早课", "Dawn Chanting", "在清晨开始修行", "Began morning practice between 05:00 and 07:00", "🌄", Tier::Silver, Anim::Sunrise),
    ("duration_5", "五分精进", "5-Minute Focus", "单次修行5分钟", "Meditated for 5 minutes in a single session", "⏱️", Tier::Bronze, Anim::Pulse),
    ("duration_30", "半时功德", "Half-Hour Merit", "单次修行30分钟", "Meditated for 30 minutes in a single session", "⏳", Tier::Silver, Anim::Hourglass),
    ("duration_60", "一时圆满", "Full-Hour Perfection", "单次修行60分钟", "Meditated for 60 minutes in a single session", "🕐", Tier::Gold, Anim::ClockChime),
    ("chant_108", "一百零八遍", "108 Mala Chants", "单次念诵108遍", "Completed 108 chants in a single session", "📿", Tier::Gold, Anim::Mala),
    ("chant_1000", "千遍精进", "1,000 Chants", "累计念诵1000遍", "Accumulated 1,000 total chants", "🙏", Tier::Platinum, Anim::Sparkle),
    ("chant_10000", "万遍圆满", "10,000 Chants", "累计念诵10000遍", "Accumulated 10,000 total chants", "🪷", Tier::Legendary, Anim::Cosmic),
    ("sessions_10", "十次精进", "10 Sessions", "累计修行10次", "Completed 10 total practice sessions", "🎯", Tier::Bronze, Anim::Target),
    ("sessions_50", "五十功德", "50 Sessions", "累计修行50次", "Completed 50 total practice sessions", "🎖️", Tier::Silver, Anim::Medal),
    ("sessions_100", "百次圆满", "100 Sessions", "累计修行100次", "Completed 100 total practice sessions", "🏅", Tier::Gold, Anim::GoldMedal),
    ("total_60min", "累计一小时", "1 Cumulative Hour", "累计修行60分钟", "Accumulated 60 minutes of practice", "⌛", Tier::Bronze, Anim::Hourglass),
    ("total_10hr", "累计十小时", "10 Cumulative Hours", "累计修行10小时", "Accumulated 10 hours of practice", "🌟", Tier::Silver, Anim::StarBurst),
    ("total_100hr", "累计百时", "100 Cumulative Hours", "累计修行100小时", "Accumulated 100 hours of practice", "💫", Tier::Platinum, Anim::Cosmic),
];

fn def_to_achievement(def: &Def, unlocked: bool, unlocked_at_ms: Option<f64>) -> Achievement {
    Achievement {
        id: def.0.to_string(),
        title: def.1.to_string(),
        title_en: def.2.to_string(),
        description: def.3.to_string(),
        description_en: def.4.to_string(),
        icon: def.5.to_string(),
        tier: def.6,
        tier_color: def.6.color_hex().to_string(),
        tier_name: def.6.name_zh().to_string(),
        animation: def.7,
        unlocked,
        unlocked_at_ms,
    }
}

/// Pure-Rust micro-achievement system faithfully ported from `achievement_system.dart`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AchievementSystem {
    pub total_sessions: u64,
    pub total_minutes: u64,
    pub total_chants: u64,
    pub consecutive_days: u64,
    pub last_session_day: Option<i64>,
    pub unlocked_ids: BTreeSet<String>,
    pub unlocked_timestamps_ms: BTreeMap<String, f64>,
}

impl AchievementSystem {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_persisted(
        total_sessions: u64,
        total_minutes: u64,
        total_chants: u64,
        consecutive_days: u64,
        last_session_day: Option<i64>,
        unlocked_ids: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            total_sessions,
            total_minutes,
            total_chants,
            consecutive_days,
            last_session_day,
            unlocked_ids: unlocked_ids.into_iter().collect(),
            unlocked_timestamps_ms: BTreeMap::new(),
        }
    }

    /// Computes local calendar day index and hour (0..23) purely from UTC epoch ms + offset.
    pub fn local_day_and_hour(unix_timestamp_ms: f64, tz_offset_minutes: i32) -> (i64, u32) {
        let local_secs = (unix_timestamp_ms / 1000.0).floor() as i64 + (tz_offset_minutes as i64) * 60;
        let day = local_secs.div_euclid(86_400);
        let hour = (local_secs.rem_euclid(86_400) / 3600) as u32;
        (day, hour)
    }

    /// Evaluates start-of-session achievements (`daily_start`, streaks, `midnight_practice`, `morning_practice`).
    /// Note: `daily_start` can re-fire on a new calendar day while permanent milestones unlock once.
    pub fn on_session_start(
        &mut self,
        unix_timestamp_ms: f64,
        tz_offset_minutes: i32,
    ) -> Vec<Achievement> {
        let (today, hour) = Self::local_day_and_hour(unix_timestamp_ms, tz_offset_minutes);
        let mut out = Vec::new();

        if self.last_session_day != Some(today) {
            if let Some(ach) = self.unlock("daily_start", unix_timestamp_ms, false) {
                out.push(ach);
            }
            if self.last_session_day == Some(today - 1) {
                self.consecutive_days = self.consecutive_days.saturating_add(1);
                self.check_thresholds(
                    self.consecutive_days,
                    &[(3, "streak_3"), (7, "streak_7"), (21, "streak_21"), (30, "streak_30"), (100, "streak_100")],
                    unix_timestamp_ms,
                    &mut out,
                );
            } else {
                self.consecutive_days = 1;
            }
            self.last_session_day = Some(today);
        }

        if hour >= 23 || hour < 1 {
            if let Some(ach) = self.unlock("midnight_practice", unix_timestamp_ms, true) {
                out.push(ach);
            }
        }
        if (5..7).contains(&hour) {
            if let Some(ach) = self.unlock("morning_practice", unix_timestamp_ms, true) {
                out.push(ach);
            }
        }
        out
    }

    /// Evaluates end-of-session achievements (`first_session`, duration, chant, session, total minute milestones).
    pub fn on_session_end(
        &mut self,
        duration_seconds: u64,
        chant_count: u64,
        _sutra: &str,
        unix_timestamp_ms: f64,
    ) -> Vec<Achievement> {
        let mut out = Vec::new();
        let duration_minutes = duration_seconds / 60;

        self.total_sessions = self.total_sessions.saturating_add(1);
        self.total_minutes = self.total_minutes.saturating_add(duration_minutes);
        self.total_chants = self.total_chants.saturating_add(chant_count);

        if self.total_sessions == 1 {
            if let Some(ach) = self.unlock("first_session", unix_timestamp_ms, true) {
                out.push(ach);
            }
        }
        self.check_thresholds(duration_minutes, &[(5, "duration_5"), (30, "duration_30"), (60, "duration_60")], unix_timestamp_ms, &mut out);
        self.check_thresholds(chant_count, &[(108, "chant_108")], unix_timestamp_ms, &mut out);
        self.check_thresholds(self.total_chants.max(chant_count), &[(1000, "chant_1000"), (10000, "chant_10000")], unix_timestamp_ms, &mut out);
        self.check_thresholds(self.total_sessions, &[(10, "sessions_10"), (50, "sessions_50"), (100, "sessions_100")], unix_timestamp_ms, &mut out);
        self.check_thresholds(self.total_minutes, &[(60, "total_60min"), (600, "total_10hr"), (6000, "total_100hr")], unix_timestamp_ms, &mut out);
        out
    }

    pub fn is_unlocked(&self, id: &str) -> bool {
        self.unlocked_ids.contains(id)
    }

    pub fn unlocked_list(&self) -> Vec<String> {
        self.unlocked_ids.iter().cloned().collect()
    }

    pub fn unlocked_count(&self) -> usize {
        self.unlocked_ids.len()
    }

    pub const fn catalog_len() -> usize {
        CATALOG.len()
    }

    /// Returns the full achievement catalog annotated with current unlock state.
    pub fn catalog_snapshot(&self) -> Vec<Achievement> {
        CATALOG
            .iter()
            .map(|def| {
                def_to_achievement(
                    def,
                    self.unlocked_ids.contains(def.0),
                    self.unlocked_timestamps_ms.get(def.0).copied(),
                )
            })
            .collect()
    }

    fn check_thresholds(&mut self, value: u64, rules: &[(u64, &str)], ts: f64, out: &mut Vec<Achievement>) {
        for &(min_val, id) in rules {
            if value >= min_val {
                if let Some(ach) = self.unlock(id, ts, true) {
                    out.push(ach);
                }
            }
        }
    }

    fn unlock(&mut self, id: &str, unix_timestamp_ms: f64, once: bool) -> Option<Achievement> {
        if once && self.unlocked_ids.contains(id) {
            return None;
        }
        let def = CATALOG.iter().find(|d| d.0 == id)?;
        self.unlocked_ids.insert(id.to_string());
        self.unlocked_timestamps_ms.insert(id.to_string(), unix_timestamp_ms);
        Some(def_to_achievement(def, true, Some(unix_timestamp_ms)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlocks_daily_midnight_streak_and_milestones() {
        let mut sys = AchievementSystem::new();
        let (d0, _) = AchievementSystem::local_day_and_hour(1_794_871_800_000.0, 0);
        let start0_ms = (d0 as f64 * 86_400.0 + 23.0 * 3600.0 + 600.0) * 1000.0;

        let unlocked = sys.on_session_start(start0_ms, 0);
        assert!(unlocked.iter().any(|a| a.id == "daily_start"));
        assert!(unlocked.iter().any(|a| a.id == "midnight_practice"));
        assert_eq!(sys.consecutive_days, 1);

        let start1_ms = ((d0 + 1) as f64 * 86_400.0 + 6.0 * 3600.0) * 1000.0;
        let u1 = sys.on_session_start(start1_ms, 0);
        assert!(u1.iter().any(|a| a.id == "morning_practice"));
        assert_eq!(sys.consecutive_days, 2);

        let start2_ms = ((d0 + 2) as f64 * 86_400.0 + 10.0 * 3600.0) * 1000.0;
        let u2 = sys.on_session_start(start2_ms, 0);
        assert!(u2.iter().any(|a| a.id == "streak_3"));

        let end_ms = start2_ms + 35.0 * 60_000.0;
        let end_unlocked = sys.on_session_end(35 * 60, 108, "金刚经", end_ms);
        assert!(end_unlocked.iter().any(|a| a.id == "first_session"));
        assert!(end_unlocked.iter().any(|a| a.id == "duration_5"));
        assert!(end_unlocked.iter().any(|a| a.id == "duration_30"));
        assert!(end_unlocked.iter().any(|a| a.id == "chant_108"));

        let end2 = sys.on_session_end(60 * 60, 900, "金刚经", end_ms + 3_600_000.0);
        assert!(end2.iter().any(|a| a.id == "duration_60"));
        assert!(end2.iter().any(|a| a.id == "chant_1000"));
        assert!(end2.iter().any(|a| a.id == "total_60min"));
    }
}
