//! Pure-Rust routine schedule & policy contracts.

use super::limits::{INPUT_LIMITS, is_bounded_string, is_calendar_date, is_iso_timestamp};
use serde::{Deserialize, Serialize};

pub const ROUTINE_MINIMUM_INTERVAL_MINUTES: u32 = 3;
pub const ROUTINE_MINIMUM_INTERVAL_SECONDS: u64 = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutineIntervalUnit {
    Minutes,
    Hours,
    Days,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutineSubDayUnit {
    Minutes,
    Hours,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RoutineDaySelection {
    EveryDay,
    DaysOfWeek { days: Vec<u8> },
    DaysOfMonth { days: Vec<u8> },
}

impl RoutineDaySelection {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::EveryDay => true,
            Self::DaysOfWeek { days } => !days.is_empty() && days.iter().all(|d| *d <= 6),
            Self::DaysOfMonth { days } => {
                !days.is_empty() && days.iter().all(|d| (1..=31).contains(d))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RoutineTimeSelection {
    AtTime {
        time: String,
    },
    Every {
        amount: u32,
        unit: RoutineSubDayUnit,
    },
}

pub fn is_routine_time(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let Some(hh) = value[..2].parse::<u8>().ok() else {
        return false;
    };
    let Some(mm) = value[3..].parse::<u8>().ok() else {
        return false;
    };
    value
        .bytes()
        .enumerate()
        .all(|(i, b)| i == 2 || b.is_ascii_digit())
        && hh <= 23
        && mm <= 59
}

impl RoutineTimeSelection {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::AtTime { time } => is_routine_time(time),
            Self::Every { amount, .. } => (1..=100_000).contains(amount),
        }
    }
}

/// All 9 `RoutineSchedule` variants (`ipc-routines.ts:L16-L30`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RoutineSchedule {
    Hourly {
        minute: u8,
    },
    Daily {
        time: String,
    },
    Weekdays {
        time: String,
    },
    Weekly {
        weekday: u8,
        time: String,
    },
    Monthly {
        day: u8,
        time: String,
    },
    Interval {
        amount: u32,
        unit: RoutineIntervalUnit,
        #[serde(rename = "anchorAt")]
        anchor_at: String,
    },
    Advanced {
        months: Vec<u8>,
        days: RoutineDaySelection,
        time: RoutineTimeSelection,
    },
    Custom {
        expression: String,
    },
    Once {
        date: String,
        time: String,
    },
}

impl RoutineSchedule {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Hourly { minute } => *minute <= 59,
            Self::Daily { time } | Self::Weekdays { time } => is_routine_time(time),
            Self::Weekly { weekday, time } => *weekday <= 6 && is_routine_time(time),
            Self::Monthly { day, time } => (1..=31).contains(day) && is_routine_time(time),
            Self::Interval {
                amount, anchor_at, ..
            } => (1..=100_000).contains(amount) && is_iso_timestamp(anchor_at),
            Self::Advanced { months, days, time } => {
                !months.is_empty()
                    && months.iter().all(|m| (1..=12).contains(m))
                    && days.is_valid()
                    && time.is_valid()
            }
            Self::Custom { expression } => {
                !expression.is_empty() && is_bounded_string(expression, INPUT_LIMITS.routine_cron)
            }
            Self::Once { date, time } => is_calendar_date(date) && is_routine_time(time),
        }
    }

    pub fn is_released_schedule(&self) -> bool {
        self.is_valid() && !matches!(self, Self::Once { .. })
    }
}

const MINIMUM_INTERVAL_MS: i64 = (ROUTINE_MINIMUM_INTERVAL_MINUTES as i64) * 60_000;
const MAX_SEARCH_DAYS: u64 = 366 * 5;
const MAX_GAP_MINUTES: i64 = 3 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutineLimitPolicy {
    Wait,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RoutineMissedPolicy {
    Skip,
    RunOnce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutineRunPlace {
    Chat,
    Thread,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutineRunKind {
    Scheduled,
    Manual,
}
