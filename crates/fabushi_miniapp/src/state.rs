use crate::achievements::{Achievement, AchievementSystem};
use crate::countries::{
    all_countries, country_by_code, country_name_zh, country_name_zh_fast, search_countries,
    CountryNode,
};
use crate::scene_math::{
    render_home_frame_lite, render_home_scene, render_zen_frame_lite, render_zen_scene,
    CanvasDrawCmd, GlobeSceneState, HomeFrameLite, ZenFrameLite, ZenSceneState,
};
use crate::sutras::{
    all_dharma_packages, all_sutras, dharma_package_by_key, format_duration_zh, format_file_size,
    format_leaderboard_bytes, sutra_by_title, DharmaPackage, Sutra,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppTab {
    #[default]
    Home,
    ZenRoom,
    Profile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RenderMode {
    #[default]
    TwoD,
    ThreeD,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LocaleCode {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

impl LocaleCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::En => "en",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        let low = s.trim().to_ascii_lowercase();
        if low.starts_with("en") {
            Self::En
        } else {
            Self::ZhCn
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiChatMessage {
    pub id: String,
    pub text: String,
    pub is_user: bool,
    pub is_error: bool,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPractice {
    pub title: String,
    pub category: String,
    pub file_path: String,
    pub selected_at_ms: i64,
    pub is_locked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedDharmaContent {
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub preview_text: String,
    pub source_url: Option<String>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BroadcastNodeDto {
    pub id: String,
    pub name: String,
    pub region: String,
    pub country_code: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub relay_kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferSessionState {
    pub session_id: String,
    pub content_title: String,
    pub content_kind: String,
    pub target_countries: Vec<String>,
    pub total_bytes: u64,
    pub uploaded_bytes: u64,
    pub chunk_size_bytes: u64,
    pub chunks_acked: u32,
    pub total_chunks: u32,
    pub progress: f64,
    pub throughput_bps: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default)]
    pub delivered_nodes: Vec<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentPlanDto {
    pub sku_id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    pub name: String,
    pub name_en: String,
    pub description: String,
    pub duration_days: u32,
    pub price_stars: i64,
    pub price_cny_minor: i64,
    pub price_usd_minor: i64,
    pub recommended: bool,
    pub features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentOrderDto {
    pub order_id: String,
    pub sku_id: String,
    pub title: String,
    pub amount_minor: i64,
    pub currency: String,
    pub allowed_rails: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rail: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pay_token: Option<String>,
    pub expires_at_unix: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_at_unix: Option<i64>,
}

pub fn default_payment_plans() -> Vec<PaymentPlanDto> {
    vec![
        PaymentPlanDto {
            sku_id: "vip_monthly".to_string(),
            kind: "vip".to_string(),
            plan_id: Some("monthly".to_string()),
            name: "月度会员".to_string(),
            name_en: "Monthly VIP".to_string(),
            description: "30 天法布施会员：3D 地球与禅室佛像、云端修行记录同步".to_string(),
            duration_days: 30,
            price_stars: 150,
            price_cny_minor: 2100,
            price_usd_minor: 299,
            recommended: false,
            features: vec![
                "解锁 3D 地球与 3D 禅室佛像".to_string(),
                "支持 Stars 与支付宝/微信/Stripe 双轨支付".to_string(),
                "云端同步功德统计与修行记录".to_string(),
            ],
        },
        PaymentPlanDto {
            sku_id: "vip_quarterly".to_string(),
            kind: "vip".to_string(),
            plan_id: Some("quarterly".to_string()),
            name: "季度会员".to_string(),
            name_en: "Quarterly VIP".to_string(),
            description: "90 天法布施会员：3D 场景与全套云端修行统计".to_string(),
            duration_days: 90,
            price_stars: 420,
            price_cny_minor: 6300,
            price_usd_minor: 899,
            recommended: false,
            features: vec![
                "解锁 3D 地球与 3D 禅室佛像".to_string(),
                "支持 Stars 与法币双轨支付".to_string(),
                "90 天持续护持与同步".to_string(),
            ],
        },
        PaymentPlanDto {
            sku_id: "vip_yearly".to_string(),
            kind: "vip".to_string(),
            plan_id: Some("yearly".to_string()),
            name: "年度会员".to_string(),
            name_en: "Annual VIP".to_string(),
            description: "365 天法布施会员：全年 3D 场景与护持权益".to_string(),
            duration_days: 365,
            price_stars: 1500,
            price_cny_minor: 25200,
            price_usd_minor: 3599,
            recommended: true,
            features: vec![
                "解锁 3D 地球与 3D 禅室佛像".to_string(),
                "支持 Stars 与支付宝/微信/Stripe 双轨支付".to_string(),
                "365 天全年法布施护持".to_string(),
            ],
        },
        PaymentPlanDto {
            sku_id: "merit_lamp_offering".to_string(),
            kind: "merit".to_string(),
            plan_id: None,
            name: "供灯祈福".to_string(),
            name_en: "Lamp Offering".to_string(),
            description: "单次随喜供灯护持全球法布施节点运行".to_string(),
            duration_days: 0,
            price_stars: 50,
            price_cny_minor: 900,
            price_usd_minor: 149,
            recommended: false,
            features: vec![
                "实时链上/账本核验回执".to_string(),
                "护持真实服务器带宽与中继节点".to_string(),
            ],
        },
        PaymentPlanDto {
            sku_id: "merit_sutra_sponsorship".to_string(),
            kind: "merit".to_string(),
            plan_id: None,
            name: "助印法宝".to_string(),
            name_en: "Sutra Sponsorship".to_string(),
            description: "随喜助印与大文件法宝中继传输护持".to_string(),
            duration_days: 0,
            price_stars: 200,
            price_cny_minor: 3600,
            price_usd_minor: 499,
            recommended: false,
            features: vec![
                "实时核验功德回执".to_string(),
                "护持全球节点法宝传输带宽".to_string(),
            ],
        },
    ]
}

pub fn normalize_payment_sku_id(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "monthly" | "vip_monthly" => "vip_monthly".to_string(),
        "quarterly" | "vip_quarterly" => "vip_quarterly".to_string(),
        "yearly" | "annual" | "vip_yearly" => "vip_yearly".to_string(),
        other => other.to_string(),
    }
}

pub fn payment_plan_by_sku(raw: &str) -> Option<PaymentPlanDto> {
    let norm = normalize_payment_sku_id(raw);
    default_payment_plans()
        .into_iter()
        .find(|p| p.sku_id == norm)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeaderboardEntryDto {
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub avatar: Option<String>,
    pub total_bytes: u64,
    pub total_bytes_formatted: String,
    pub total_records: u64,
    pub total_count: u64,
    pub total_duration: u64,
    pub total_days: u64,
    pub latest_sutra: Option<String>,
    pub latest_record_date: Option<String>,
    pub rank: u32,
    pub follower_count: u64,
    pub following_count: u64,
    pub is_following: bool,
    pub is_self: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PracticeRecordDto {
    pub id: i64,
    pub sutra_name: String,
    pub sutra_source: String,
    pub duration_minutes: u32,
    pub chant_count: u32,
    pub record_date: String,
    pub local_time: String,
    pub is_manual: bool,
    pub notes: Option<String>,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SubjectStatsDto {
    pub sutra_name: String,
    pub count: u64,
    pub duration_minutes: u64,
    pub days: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PracticeStatsDto {
    pub today_sutra: Option<String>,
    pub today_count: u64,
    pub today_duration_minutes: u64,
    pub total_records: u64,
    pub total_count: u64,
    pub total_duration_minutes: u64,
    pub total_days: u64,
    pub consecutive_days: u64,
    pub by_subject: Vec<SubjectStatsDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProfileDto {
    #[serde(default)]
    pub authenticated: bool,
    #[serde(default)]
    pub openid: String,
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub avatar_url: String,
    pub bio: String,
    pub user_no: i64,
    pub is_vip: bool,
    pub vip_plan: String,
    pub vip_expires_at: Option<String>,
    pub is_admin: bool,
    pub locale: String,
    pub total_transfer_bytes: u64,
    pub total_transfer_count: u64,
    pub total_practice_sessions: u64,
    pub total_practice_minutes: u64,
    pub total_practice_chants: u64,
    pub consecutive_days: u64,
    pub locked_practice_title: Option<String>,
}

impl Default for UserProfileDto {
    fn default() -> Self {
        Self {
            authenticated: false,
            openid: String::new(),
            user_id: 0,
            username: String::new(),
            display_name: String::new(),
            avatar_url: String::new(),
            bio: String::new(),
            user_no: 0,
            is_vip: false,
            vip_plan: "free".to_string(),
            vip_expires_at: None,
            is_admin: false,
            locale: "zh-CN".to_string(),
            total_transfer_bytes: 0,
            total_transfer_count: 0,
            total_practice_sessions: 0,
            total_practice_minutes: 0,
            total_practice_chants: 0,
            consecutive_days: 0,
            locked_practice_title: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MembershipPlanInfo {
    pub id: String,
    pub name: String,
    pub name_en: String,
    pub price: String,
    pub duration_label: String,
    pub duration_days: u32,
    pub recommended: bool,
    pub features: Vec<String>,
}

pub fn membership_plans() -> Vec<MembershipPlanInfo> {
    default_payment_plans()
        .into_iter()
        .filter(|p| p.kind == "vip")
        .map(|p| MembershipPlanInfo {
            id: p.sku_id,
            name: p.name,
            name_en: p.name_en,
            price: format!(
                "¥{:.2} / {} ⭐",
                p.price_cny_minor as f64 / 100.0,
                p.price_stars
            ),
            duration_label: format!("{}天", p.duration_days),
            duration_days: p.duration_days,
            recommended: p.recommended,
            features: p.features,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingReflectionSession {
    pub sutra: String,
    pub duration_seconds: u64,
    pub duration_minutes: u32,
    pub chant_count: u32,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalizedStrings {
    pub app_title: String,
    pub tab_home: String,
    pub tab_zen: String,
    pub tab_profile: String,
    pub online_global_prefix: String,
    pub ask_ai_hint: String,
    pub dharma_hint: String,
    pub global_pudu: String,
    pub leaderboard_title: String,
    pub start_practice: String,
    pub end_practice: String,
    pub tap_to_count: String,
    pub chant_unit: String,
    pub circumambulate: String,
    pub select_practice_title: String,
    pub practice_records_title: String,
    pub membership_title: String,
    pub edit_profile: String,
}

impl LocalizedStrings {
    pub fn for_locale(locale: LocaleCode) -> Self {
        match locale {
            LocaleCode::ZhCn => Self {
                app_title: "全球法布施".to_string(),
                tab_home: "首页".to_string(),
                tab_zen: "禅室".to_string(),
                tab_profile: "我的".to_string(),
                online_global_prefix: "🌍 实时在线:".to_string(),
                ask_ai_hint: "问问 AI".to_string(),
                dharma_hint: "输入法布施文字或选择本地文件".to_string(),
                global_pudu: "全球普渡".to_string(),
                leaderboard_title: "全球布施排行榜".to_string(),
                start_practice: "开始修行".to_string(),
                end_practice: "结束修行".to_string(),
                tap_to_count: "点击屏幕计数".to_string(),
                chant_unit: "遍".to_string(),
                circumambulate: "绕佛".to_string(),
                select_practice_title: "一门深入 · 选择主修功课".to_string(),
                practice_records_title: "修行记录".to_string(),
                membership_title: "法布施会员与护持".to_string(),
                edit_profile: "编辑资料".to_string(),
            },
            LocaleCode::En => Self {
                app_title: "Global Dharma".to_string(),
                tab_home: "Home".to_string(),
                tab_zen: "Zen Room".to_string(),
                tab_profile: "Profile".to_string(),
                online_global_prefix: "🌍 Live online:".to_string(),
                ask_ai_hint: "Ask Dharma AI".to_string(),
                dharma_hint: "Enter Dharma text or attach a local file".to_string(),
                global_pudu: "Global Dharma".to_string(),
                leaderboard_title: "Global Offering Leaderboard".to_string(),
                start_practice: "Start Practice".to_string(),
                end_practice: "End Practice".to_string(),
                tap_to_count: "Tap anywhere to count".to_string(),
                chant_unit: "chants".to_string(),
                circumambulate: "Circumambulate".to_string(),
                select_practice_title: "One Practice · Lock Main Sutra".to_string(),
                practice_records_title: "Practice Records".to_string(),
                membership_title: "Dharma VIP & Offerings".to_string(),
                edit_profile: "Edit Profile".to_string(),
            },
        }
    }
}

/// All UI commands dispatched from canvas/DOM into the Rust state machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiCommand {
    InitBootstrap,
    SelectTab { tab: AppTab },
    SetLocale { locale: LocaleCode },
    SelectHomeRenderMode { mode: RenderMode },
    SelectZenRenderMode { mode: RenderMode },
    DragScene { dx: f64, dy: f64 },
    SetComposerText { text: String },
    TogglePlusMenu { open: Option<bool> },
    ActivateDharmaMode,
    ClearDharmaMode,
    SelectDharmaSutra { title: String },
    SelectDharmaPackage { key: String },
    AttachCustomFile { name: String, size_bytes: u64, preview_text: Option<String> },
    ClearSelectedContent,
    ToggleLooping,
    OpenRegionSelector { open: bool },
    SetRegionSearchQuery { query: String },
    ToggleRegionAll { selected: bool },
    ToggleRegionCountry { code: String },
    SetFieldEnergyMode { enabled: bool },
    SetLocalLoopbackEnabled { enabled: bool },
    ApplyRegionSelection {
        country_codes: Vec<String>,
        field_energy: bool,
        local_loopback: bool,
    },
    SubmitComposer,
    StopTransfer,
    StopAiGeneration,
    OpenLeaderboard { open: bool },
    RefreshLeaderboard,
    SelectLeaderboardUser { username: Option<String> },
    ToggleFollow { target_username: String },
    OpenPracticeLeaderboard { open: bool },
    OpenPracticeSelector { open: bool },
    SelectAndLockPractice { title: String },
    OpenSutraReader { open: bool, title: Option<String> },
    StartPracticeSession,
    PausePracticeSession,
    ResumePracticeSession,
    IncrementChant,
    UndoChant,
    ToggleCircumambulation,
    EndPracticeSession,
    SaveReflection { notes: String },
    SkipReflection,
    DismissAchievementPopup,
    OpenPracticeRecords { open: bool },
    AddPracticeRecord {
        sutra_name: String,
        chant_count: u32,
        duration_minutes: u32,
        record_date: String,
        local_time: String,
        notes: Option<String>,
    },
    UpdatePracticeRecord {
        id: i64,
        sutra_name: String,
        chant_count: u32,
        duration_minutes: u32,
        record_date: String,
        local_time: String,
        notes: Option<String>,
    },
    DeletePracticeRecord { id: i64 },
    OpenMembership { open: bool },
    UnlockMembership { plan: String },
    OpenEditProfile { open: bool },
    UpdateProfile { display_name: String, bio: String },
    ClearToast,

    // Real server-driven auth, streaming broadcast, node discovery, and payment commands
    AuthSessionUpdated {
        profile: UserProfileDto,
        openid: String,
    },
    AuthSignedOut,
    TransferSessionStarted {
        session_id: String,
        content_title: String,
        content_kind: String,
        target_countries: Vec<String>,
        total_bytes: u64,
        chunk_size_bytes: u64,
        total_chunks: u32,
    },
    TransferChunkAcked {
        session_id: String,
        chunk_index: u32,
        chunk_bytes: u64,
        received_bytes: u64,
        total_bytes: u64,
        throughput_bps: u64,
        #[serde(default)]
        country_code: Option<String>,
        #[serde(default)]
        beam_duration_ms: Option<f64>,
    },
    TransferLocalProgress {
        session_id: String,
        #[serde(default)]
        loopback_rounds: u64,
        #[serde(default)]
        field_pulses: u64,
        #[serde(default)]
        bytes_delta: u64,
        #[serde(default)]
        throughput_bps: u64,
        #[serde(default)]
        label: Option<String>,
    },
    TransferCompleted {
        session_id: String,
        verified_bytes: u64,
        sha256: String,
        delivered_nodes: Vec<String>,
        total_transfer_bytes: u64,
        total_transfer_count: u64,
        #[serde(default)]
        leaderboard: Option<Vec<LeaderboardEntryDto>>,
    },
    TransferFailed {
        #[serde(default)]
        session_id: Option<String>,
        error: String,
    },
    TransferCancelled {
        #[serde(default)]
        session_id: Option<String>,
    },
    NodesLoaded {
        nodes: Vec<BroadcastNodeDto>,
    },
    PlansLoaded {
        plans: Vec<PaymentPlanDto>,
    },
    PaymentOrderCreated {
        order: PaymentOrderDto,
    },
    PaymentVerified {
        order: PaymentOrderDto,
        profile: UserProfileDto,
    },
    PaymentFailed {
        #[serde(default)]
        order_id: Option<String>,
        error: String,
    },
}

/// Outbound HTTP & host bridge effects requested by the state machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HttpActionEffect {
    Bootstrap,
    FetchNodes,
    FetchPaymentPlans,
    StartRealBroadcast {
        content_title: String,
        content_kind: String,
        target_countries: Vec<String>,
        size_bytes: u64,
    },
    CancelRealBroadcast {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    CreatePaymentOrder {
        sku_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        currency: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preferred_rail: Option<String>,
    },
    VerifyPaymentOrder {
        order_id: String,
    },
    SavePracticeSession {
        sutra: String,
        duration_minutes: u32,
        chant_count: u32,
        start_time_ms: i64,
        end_time_ms: i64,
        notes: Option<String>,
    },
    CreatePracticeRecord {
        sutra_name: String,
        chant_count: u32,
        duration_minutes: u32,
        record_date: String,
        local_time: String,
        notes: Option<String>,
    },
    UpdatePracticeRecord {
        id: i64,
        sutra_name: String,
        chant_count: u32,
        duration_minutes: u32,
        record_date: String,
        local_time: String,
        notes: Option<String>,
    },
    DeletePracticeRecord {
        id: i64,
    },
    UpdateProfile {
        display_name: Option<String>,
        bio: Option<String>,
        locked_practice: Option<LockedPractice>,
        locale: Option<String>,
    },
    ToggleFollow {
        target_username: String,
    },
    FetchLeaderboard {
        kind: String,
    },
    Heartbeat {
        activity_type: String,
    },
    SendAiChat {
        message: String,
        history: Vec<AiChatMessage>,
    },
    SyncCloudStorage {
        key: String,
        value: String,
    },
    EmitWebAppData {
        data: String,
    },
}

/// Inbound HTTP response payloads fed back via `apply_http_effect`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HttpResponsePayload {
    Bootstrap {
        #[serde(default)]
        authenticated: bool,
        profile: UserProfileDto,
        #[serde(default)]
        locked_practice: Option<LockedPractice>,
        #[serde(default)]
        leaderboard: Vec<LeaderboardEntryDto>,
        #[serde(default)]
        practice_leaderboard: Vec<LeaderboardEntryDto>,
        #[serde(default)]
        practice_records: Vec<PracticeRecordDto>,
        #[serde(default)]
        practice_stats: PracticeStatsDto,
        #[serde(default)]
        unlocked_achievement_ids: Vec<String>,
        #[serde(default)]
        online_global_sending_count: u64,
        #[serde(default)]
        online_zen_room_count: u64,
        #[serde(default)]
        nodes: Vec<BroadcastNodeDto>,
        #[serde(default)]
        payment_plans: Vec<PaymentPlanDto>,
    },
    AuthSession {
        profile: UserProfileDto,
    },
    NodesLoaded {
        nodes: Vec<BroadcastNodeDto>,
    },
    PlansLoaded {
        plans: Vec<PaymentPlanDto>,
    },
    PaymentOrderCreated {
        order: PaymentOrderDto,
    },
    PaymentVerified {
        order: PaymentOrderDto,
        profile: UserProfileDto,
    },
    TransferRecorded {
        total_transfer_bytes: u64,
        total_transfer_count: u64,
        #[serde(default)]
        leaderboard: Option<Vec<LeaderboardEntryDto>>,
    },
    PracticeSessionSaved {
        record: PracticeRecordDto,
        practice_stats: PracticeStatsDto,
        profile: UserProfileDto,
        #[serde(default)]
        synced_to_cloud: bool,
    },
    PracticeRecordsRefreshed {
        practice_records: Vec<PracticeRecordDto>,
        practice_stats: PracticeStatsDto,
    },
    ProfileUpdated {
        profile: UserProfileDto,
        #[serde(default)]
        locked_practice: Option<LockedPractice>,
    },
    MembershipActivated {
        profile: UserProfileDto,
    },
    FollowToggled {
        target_username: String,
        is_following: bool,
        follower_count: u64,
    },
    LeaderboardFetched {
        kind: String,
        entries: Vec<LeaderboardEntryDto>,
    },
    HeartbeatAck {
        activity_type: String,
        online_count: u64,
    },
    AiChatReply {
        reply: String,
    },
    AiChatUnavailable {
        message: String,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CountryOptionView {
    pub code: String,
    pub name_zh: String,
    pub name_en: String,
    pub continent: String,
    pub selected: bool,
}

/// Full immutable UI snapshot serialized across WASM/DOM boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewModelSnapshot {
    pub active_tab: AppTab,
    pub locale: LocaleCode,
    pub strings: LocalizedStrings,
    pub authenticated: bool,
    pub home_render_mode: RenderMode,
    pub zen_render_mode: RenderMode,
    pub can_use_3d: bool,
    pub online_global_sending_count: u64,
    pub online_zen_room_count: u64,
    pub is_dharma_composer_mode: bool,
    pub is_plus_menu_open: bool,
    pub composer_text: String,
    pub is_ai_generating: bool,
    pub ai_messages: Vec<AiChatMessage>,
    pub region_summary: String,
    pub country_list: Vec<String>,
    pub is_global_send_enabled: bool,
    pub is_looping: bool,
    pub is_field_energy_mode: bool,
    pub is_local_loopback_enabled: bool,
    pub selected_content: Option<SelectedDharmaContent>,
    pub is_preparing_send: bool,
    pub is_transferring: bool,
    pub current_sending_scripture: String,
    pub current_sending_country: String,
    pub current_country_progress: f64,
    pub is_current_material_completed: bool,
    pub global_sent_count: u64,
    pub global_data_sent_formatted: String,
    pub verified_bytes_sent: u64,
    pub total_bytes_to_send: u64,
    pub transfer_throughput_bps: u64,
    pub transfer_chunks_acked: u32,
    pub transfer_total_chunks: u32,
    pub last_verified_sha256: Option<String>,
    pub transfer_session: Option<TransferSessionState>,
    pub nodes: Vec<BroadcastNodeDto>,
    pub payment_plans: Vec<PaymentPlanDto>,
    pub active_payment_order: Option<PaymentOrderDto>,
    pub loop_count: u64,
    pub loopback_count: u64,
    pub field_broadcast_count: u64,
    pub is_region_selector_open: bool,
    pub region_search_query: String,
    pub region_countries: Vec<CountryOptionView>,
    pub is_leaderboard_open: bool,
    pub leaderboard: Vec<LeaderboardEntryDto>,
    pub selected_leaderboard_entry: Option<LeaderboardEntryDto>,
    pub is_practice_leaderboard_open: bool,
    pub practice_leaderboard: Vec<LeaderboardEntryDto>,
    pub locked_practice: Option<LockedPractice>,
    pub is_practice_selector_open: bool,
    pub is_sutra_reader_open: bool,
    pub reader_title: String,
    pub reader_category: String,
    pub reader_content: String,
    pub is_in_session: bool,
    pub is_paused: bool,
    pub session_elapsed_secs: u64,
    pub session_duration_formatted: String,
    pub chant_count: u32,
    pub can_undo_chant: bool,
    pub is_circumambulating: bool,
    pub incense_progress: f64,
    pub is_reflection_open: bool,
    pub pending_reflection: Option<PendingReflectionSession>,
    pub recent_unlocked_achievement: Option<Achievement>,
    pub achievements: Vec<Achievement>,
    pub profile: UserProfileDto,
    pub is_practice_records_open: bool,
    pub practice_records: Vec<PracticeRecordDto>,
    pub practice_stats: PracticeStatsDto,
    pub is_membership_open: bool,
    pub membership_plans: Vec<MembershipPlanInfo>,
    pub is_edit_profile_open: bool,
    pub toast_message: Option<String>,
    pub sutras: Vec<Sutra>,
    pub dharma_packages: Vec<DharmaPackage>,
    pub globe_rot_lon_deg: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchResult {
    pub snapshot: ViewModelSnapshot,
    pub draw_commands: Vec<CanvasDrawCmd>,
    pub effects: Vec<HttpActionEffect>,
}

/// Compact per-frame live metrics (~450-650 bytes JSON) avoiding cloning/serializing
/// 249 countries, 8 full sutra texts, packages, and achievements on animation ticks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveMetricsSnapshot {
    pub active_tab: AppTab,
    pub authenticated: bool,
    pub home_render_mode: RenderMode,
    pub zen_render_mode: RenderMode,
    pub can_use_3d: bool,
    pub online_global_sending_count: u64,
    pub online_zen_room_count: u64,
    pub is_transferring: bool,
    pub is_current_material_completed: bool,
    pub current_sending_scripture: String,
    pub current_sending_country: String,
    pub current_country_progress: f64,
    pub global_sent_count: u64,
    pub global_data_sent_formatted: String,
    pub verified_bytes_sent: u64,
    pub total_bytes_to_send: u64,
    pub transfer_throughput_bps: u64,
    pub transfer_chunks_acked: u32,
    pub transfer_total_chunks: u32,
    pub last_verified_sha256: Option<String>,
    pub is_looping: bool,
    pub loop_count: u64,
    pub is_field_energy_mode: bool,
    pub field_broadcast_count: u64,
    pub is_local_loopback_enabled: bool,
    pub loopback_count: u64,
    pub is_in_session: bool,
    pub is_paused: bool,
    pub session_elapsed_secs: u64,
    pub session_duration_formatted: String,
    pub chant_count: u32,
    pub is_circumambulating: bool,
    pub incense_progress: f64,
    pub globe_rot_lon_deg: f64,
    pub total_transfer_bytes: u64,
    pub total_transfer_count: u64,
    pub has_active_animation: bool,
}

/// Lightweight frame tick output emitted by `tick_frame()` when UI structure is unchanged.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameTickResult {
    pub live_metrics: LiveMetricsSnapshot,
    pub draw_commands: Vec<CanvasDrawCmd>,
    pub effects: Vec<HttpActionEffect>,
    pub toast_message: Option<String>,
}

#[derive(Debug, Clone)]
struct TransferTarget {
    name_zh: String,
    lat: f64,
    lng: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabushiClientState {
    pub active_tab: AppTab,
    pub locale: LocaleCode,
    pub authenticated: bool,
    pub home_render_mode: RenderMode,
    pub zen_render_mode: RenderMode,
    pub user_lat: f64,
    pub user_lng: f64,
    pub tz_offset_minutes: i32,
    pub now_ms: f64,
    pub last_viewport_w: f64,
    pub last_viewport_h: f64,

    // Online counters (real server-reported counts only; 0 when disconnected)
    pub online_global_sending_count: u64,
    pub online_zen_room_count: u64,

    // Home composer & AI chat
    pub is_dharma_composer_mode: bool,
    pub is_plus_menu_open: bool,
    pub composer_text: String,
    pub is_ai_generating: bool,
    pub ai_messages: Vec<AiChatMessage>,
    pub country_list: Vec<String>,
    pub is_global_send_enabled: bool,
    pub is_looping: bool,
    pub is_field_energy_mode: bool,
    pub is_local_loopback_enabled: bool,
    pub selected_content: Option<SelectedDharmaContent>,

    // Active real server-verified broadcast state
    pub is_preparing_send: bool,
    pub is_transferring: bool,
    pub current_sending_scripture: String,
    pub current_sending_country: String,
    pub current_country_progress: f64,
    pub is_current_material_completed: bool,
    pub global_sent_count: u64,
    pub global_data_sent_bytes: u64,
    pub loop_count: u64,
    pub loopback_count: u64,
    pub field_broadcast_count: u64,
    pub transfer_session: Option<TransferSessionState>,
    pub last_verified_sha256: Option<String>,
    pub nodes: Vec<BroadcastNodeDto>,
    pub payment_plans: Vec<PaymentPlanDto>,
    pub active_payment_order: Option<PaymentOrderDto>,
    #[serde(skip)]
    transfer_targets: Vec<TransferTarget>,

    // Modals & sheets
    pub is_region_selector_open: bool,
    pub region_search_query: String,
    pub is_leaderboard_open: bool,
    pub leaderboard: Vec<LeaderboardEntryDto>,
    pub selected_leaderboard_username: Option<String>,
    pub is_practice_leaderboard_open: bool,
    pub practice_leaderboard: Vec<LeaderboardEntryDto>,

    // Zen Room
    pub locked_practice: Option<LockedPractice>,
    pub is_practice_selector_open: bool,
    pub is_sutra_reader_open: bool,
    pub reader_title: String,
    pub reader_category: String,
    pub reader_content: String,
    pub is_in_session: bool,
    pub is_paused: bool,
    pub session_elapsed_secs: f64,
    pub session_start_ms: i64,
    pub chant_count: u32,
    pub undo_stack_depth: u32,
    pub is_circumambulating: bool,
    pub is_reflection_open: bool,
    pub pending_reflection: Option<PendingReflectionSession>,
    pub achievement_system: AchievementSystem,
    pub recent_unlocked_achievement: Option<Achievement>,

    // Profile, Records & VIP
    pub profile: UserProfileDto,
    pub is_practice_records_open: bool,
    pub practice_records: Vec<PracticeRecordDto>,
    pub practice_stats: PracticeStatsDto,
    pub is_membership_open: bool,
    pub is_edit_profile_open: bool,
    pub toast_message: Option<String>,

    // Scene states
    pub globe_scene: GlobeSceneState,
    pub zen_scene: ZenSceneState,
}

impl Default for FabushiClientState {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl FabushiClientState {
    pub fn new(initial_now_ms: f64) -> Self {
        Self {
            active_tab: AppTab::Home,
            locale: LocaleCode::ZhCn,
            authenticated: false,
            home_render_mode: RenderMode::TwoD,
            zen_render_mode: RenderMode::TwoD,
            user_lat: 0.0,
            user_lng: 0.0,
            tz_offset_minutes: 480,
            now_ms: initial_now_ms,
            last_viewport_w: 420.0,
            last_viewport_h: 780.0,
            online_global_sending_count: 0,
            online_zen_room_count: 0,
            is_dharma_composer_mode: false,
            is_plus_menu_open: false,
            composer_text: String::new(),
            is_ai_generating: false,
            ai_messages: Vec::new(),
            country_list: vec!["ALL".to_string()],
            is_global_send_enabled: true,
            is_looping: false,
            is_field_energy_mode: false,
            is_local_loopback_enabled: false,
            selected_content: None,
            is_preparing_send: false,
            is_transferring: false,
            current_sending_scripture: String::new(),
            current_sending_country: String::new(),
            current_country_progress: 0.0,
            is_current_material_completed: false,
            global_sent_count: 0,
            global_data_sent_bytes: 0,
            loop_count: 0,
            loopback_count: 0,
            field_broadcast_count: 0,
            transfer_session: None,
            last_verified_sha256: None,
            nodes: Vec::new(),
            payment_plans: default_payment_plans(),
            active_payment_order: None,
            transfer_targets: Vec::new(),
            is_region_selector_open: false,
            region_search_query: String::new(),
            is_leaderboard_open: false,
            leaderboard: Vec::new(),
            selected_leaderboard_username: None,
            is_practice_leaderboard_open: false,
            practice_leaderboard: Vec::new(),
            locked_practice: None,
            is_practice_selector_open: false,
            is_sutra_reader_open: false,
            reader_title: String::new(),
            reader_category: String::new(),
            reader_content: String::new(),
            is_in_session: false,
            is_paused: false,
            session_elapsed_secs: 0.0,
            session_start_ms: 0,
            chant_count: 0,
            undo_stack_depth: 0,
            is_circumambulating: false,
            is_reflection_open: false,
            pending_reflection: None,
            achievement_system: AchievementSystem::new(),
            recent_unlocked_achievement: None,
            profile: UserProfileDto::default(),
            is_practice_records_open: false,
            practice_records: Vec::new(),
            practice_stats: PracticeStatsDto::default(),
            is_membership_open: false,
            is_edit_profile_open: false,
            toast_message: None,
            globe_scene: GlobeSceneState::default(),
            zen_scene: ZenSceneState::default(),
        }
    }

    pub fn can_use_3d(&self) -> bool {
        self.authenticated && (self.profile.is_vip || self.profile.is_admin)
    }

    pub fn set_initial_tab_from_query(&mut self, tab: &str) {
        self.active_tab = match tab.trim().to_ascii_lowercase().as_str() {
            "meditation" | "meditation-room" | "zen" => AppTab::ZenRoom,
            "profile" | "me" | "mine" => AppTab::Profile,
            _ => AppTab::Home,
        };
    }

    pub fn region_summary(&self) -> String {
        let mut labels = Vec::new();
        if self.is_global_send_enabled && !self.country_list.is_empty() {
            if self.country_list.iter().any(|c| c == "ALL") {
                labels.push(if self.locale == LocaleCode::En {
                    "Global".to_string()
                } else {
                    "全球".to_string()
                });
            } else {
                let names: Vec<String> = self
                    .country_list
                    .iter()
                    .filter_map(|code| country_name_zh_fast(code).map(ToString::to_string))
                    .collect();
                if names.len() <= 2 && !names.is_empty() {
                    labels.push(names.join("、"));
                } else if !names.is_empty() {
                    labels.push(format!("{} 个国家", names.len()));
                }
            }
        }
        if self.is_local_loopback_enabled {
            labels.push(if self.locale == LocaleCode::En {
                "Prayer Wheel".to_string()
            } else {
                "本地转经轮".to_string()
            });
        }
        if self.is_field_energy_mode {
            labels.push(if self.locale == LocaleCode::En {
                "Field Energy".to_string()
            } else {
                "本地场能".to_string()
            });
        }
        if labels.is_empty() {
            if self.locale == LocaleCode::En {
                "None".to_string()
            } else {
                "未选择".to_string()
            }
        } else {
            labels.join(if self.locale == LocaleCode::En { ", " } else { "、" })
        }
    }

    /// Resets transient transfer session state without altering durable profile totals.
    pub fn clear_transfer_session_counters(&mut self) {
        self.transfer_session = None;
        self.is_preparing_send = false;
        self.is_transferring = false;
        self.current_country_progress = 0.0;
        self.is_current_material_completed = false;
        self.globe_scene.clear_beams();
    }

    /// Validates preconditions for headless staging without fabricating transmitted bytes.
    /// Headless WASM has zero outbound network access, so this stages content for real
    /// upload (`is_preparing_send = true`, `is_transferring = false`) without crediting bytes.
    pub fn start_headless_dharma_transfer(&mut self) -> bool {
        let Some(content) = self.selected_content.clone() else {
            return false;
        };
        if !self.is_global_send_enabled || self.country_list.is_empty() {
            self.toast_message = Some("请至少选择一个目标地区".to_string());
            return false;
        }
        self.is_preparing_send = true;
        self.is_transferring = false;
        self.current_sending_scripture = content.title;
        self.current_sending_country = if self.country_list.iter().any(|c| c == "ALL") {
            "全球".to_string()
        } else {
            self.country_list
                .first()
                .and_then(|c| country_name_zh_fast(c).map(ToString::to_string))
                .unwrap_or_else(|| self.country_list.join(","))
        };
        self.is_current_material_completed = false;
        self.current_country_progress = 0.0;
        true
    }

    /// Executes a `UiCommand` state transition without building a full `ViewModelSnapshot`
    /// or `Vec<CanvasDrawCmd>` (fast path for headless WASM tool execution).
    pub fn dispatch_logic_only(&mut self, cmd: UiCommand) -> Vec<HttpActionEffect> {
        let mut effects = Vec::new();
        match cmd {
            UiCommand::InitBootstrap => {
                effects.push(HttpActionEffect::Bootstrap);
                effects.push(HttpActionEffect::FetchNodes);
                effects.push(HttpActionEffect::FetchPaymentPlans);
            }
            UiCommand::SelectTab { tab } => {
                self.active_tab = tab;
                self.is_plus_menu_open = false;
                if tab == AppTab::ZenRoom {
                    if self.is_in_session && self.is_paused {
                        self.is_paused = false;
                    }
                    if self.authenticated {
                        effects.push(HttpActionEffect::Heartbeat {
                            activity_type: "zen_room".to_string(),
                        });
                    }
                } else {
                    if self.is_in_session && !self.is_paused {
                        self.is_paused = true;
                    }
                    if tab == AppTab::Home && self.authenticated {
                        effects.push(HttpActionEffect::Heartbeat {
                            activity_type: "global_sending".to_string(),
                        });
                    }
                }
            }
            UiCommand::SetLocale { locale } => {
                self.locale = locale;
                self.profile.locale = locale.as_str().to_string();
                if self.authenticated {
                    effects.push(HttpActionEffect::UpdateProfile {
                        display_name: None,
                        bio: None,
                        locked_practice: None,
                        locale: Some(self.profile.locale.clone()),
                    });
                }
            }
            UiCommand::SelectHomeRenderMode { mode } => {
                if mode == RenderMode::ThreeD && !self.can_use_3d() {
                    self.home_render_mode = RenderMode::TwoD;
                    self.toast_message = Some(if self.authenticated {
                        "3D 模式为有效会员专享，请先通过官方支付开通会员。".to_string()
                    } else {
                        "请先登录 Fabushi 账号并开通会员以解锁 3D 模式。".to_string()
                    });
                    self.is_membership_open = true;
                } else {
                    self.home_render_mode = mode;
                    self.globe_scene.tilt_lat_deg = if mode == RenderMode::ThreeD {
                        12.0
                    } else {
                        0.0
                    };
                }
            }
            UiCommand::SelectZenRenderMode { mode } => {
                if mode == RenderMode::ThreeD && !self.can_use_3d() {
                    self.zen_render_mode = RenderMode::TwoD;
                    self.toast_message = Some(if self.authenticated {
                        "3D 模式为有效会员专享，请先通过官方支付开通会员。".to_string()
                    } else {
                        "请先登录 Fabushi 账号并开通会员以解锁 3D 模式。".to_string()
                    });
                    self.is_membership_open = true;
                } else {
                    self.zen_render_mode = mode;
                }
            }
            UiCommand::DragScene { dx, dy } => match self.active_tab {
                AppTab::Home => {
                    let is_3d = self.home_render_mode == RenderMode::ThreeD && self.can_use_3d();
                    self.globe_scene.drag(dx, dy, is_3d);
                }
                AppTab::ZenRoom => {
                    self.zen_scene.drag(dx, dy);
                }
                AppTab::Profile => {}
            },
            UiCommand::SetComposerText { text } => {
                self.composer_text = text;
            }
            UiCommand::TogglePlusMenu { open } => {
                self.is_plus_menu_open = open.unwrap_or(!self.is_plus_menu_open);
            }
            UiCommand::ActivateDharmaMode => {
                self.is_plus_menu_open = false;
                if self.country_list.is_empty() {
                    self.country_list = vec!["ALL".to_string()];
                }
                self.is_global_send_enabled = true;
                self.is_dharma_composer_mode = true;
            }
            UiCommand::ClearDharmaMode => {
                self.is_dharma_composer_mode = false;
                self.composer_text.clear();
                self.selected_content = None;
            }
            UiCommand::SelectDharmaSutra { title } => {
                self.is_plus_menu_open = false;
                self.is_dharma_composer_mode = true;
                if let Some(sutra) = sutra_by_title(&title) {
                    let bytes = sutra.content.len() as u64;
                    self.selected_content = Some(SelectedDharmaContent {
                        kind: "佛典经文".to_string(),
                        title: sutra.title.clone(),
                        subtitle: format!("{} · {}", sutra.category, format_file_size(bytes)),
                        preview_text: sutra.content.clone(),
                        source_url: None,
                        size_bytes: bytes,
                    });
                }
            }
            UiCommand::SelectDharmaPackage { key } => {
                self.is_plus_menu_open = false;
                self.is_dharma_composer_mode = true;
                if let Some(pkg) = dharma_package_by_key(&key) {
                    if !pkg.available_for_local_transfer {
                        self.toast_message = Some(format!(
                            "远程 R2 法宝包《{}》未配置可下载源，暂不支持真实传输；请选择内置佛经或本机文件。",
                            pkg.display_name
                        ));
                    } else {
                        self.selected_content = Some(SelectedDharmaContent {
                            kind: "素材文件".to_string(),
                            title: pkg.display_name.clone(),
                            subtitle: format_leaderboard_bytes(pkg.size_bytes),
                            preview_text: pkg.key.clone(),
                            source_url: None,
                            size_bytes: pkg.size_bytes,
                        });
                    }
                }
            }
            UiCommand::AttachCustomFile {
                name,
                size_bytes,
                preview_text,
            } => {
                self.is_plus_menu_open = false;
                self.is_dharma_composer_mode = true;
                let clean_name = name.trim().to_string();
                let final_name = if clean_name.is_empty() {
                    "自定义文件".to_string()
                } else {
                    clean_name
                };
                let effective_bytes = preview_text
                    .as_ref()
                    .map(|p| size_bytes.max(p.len() as u64))
                    .unwrap_or(size_bytes);
                let kind = if preview_text.is_some() {
                    "佛典经文"
                } else {
                    "本机文件"
                };
                let preview = preview_text.unwrap_or_else(|| {
                    format!(
                        "文件名: {final_name}\n真实大小: {}",
                        format_file_size(effective_bytes)
                    )
                });
                self.selected_content = Some(SelectedDharmaContent {
                    kind: kind.to_string(),
                    title: final_name,
                    subtitle: format_file_size(effective_bytes),
                    preview_text: preview,
                    source_url: None,
                    size_bytes: effective_bytes,
                });
            }
            UiCommand::ClearSelectedContent => {
                self.selected_content = None;
            }
            UiCommand::ToggleLooping => {
                self.is_looping = !self.is_looping;
            }
            UiCommand::OpenRegionSelector { open } => {
                self.is_region_selector_open = open;
                if !open {
                    self.region_search_query.clear();
                }
            }
            UiCommand::SetRegionSearchQuery { query } => {
                self.region_search_query = query;
            }
            UiCommand::ToggleRegionAll { selected } => {
                if selected {
                    self.country_list = vec!["ALL".to_string()];
                    self.is_global_send_enabled = true;
                } else {
                    self.country_list.retain(|c| c != "ALL");
                    self.is_global_send_enabled = !self.country_list.is_empty();
                }
            }
            UiCommand::ToggleRegionCountry { code } => {
                let norm = code.trim().to_ascii_uppercase();
                self.country_list.retain(|c| c != "ALL");
                if let Some(pos) = self.country_list.iter().position(|c| c == &norm) {
                    self.country_list.remove(pos);
                } else if country_name_zh_fast(&norm).is_some() {
                    self.country_list.push(norm);
                }
                self.is_global_send_enabled = !self.country_list.is_empty();
            }
            UiCommand::SetFieldEnergyMode { enabled } => {
                self.is_field_energy_mode = enabled;
                if !enabled {
                    self.field_broadcast_count = 0;
                }
            }
            UiCommand::SetLocalLoopbackEnabled { enabled } => {
                self.is_local_loopback_enabled = enabled;
                if !enabled {
                    self.loopback_count = 0;
                }
            }
            UiCommand::ApplyRegionSelection {
                country_codes,
                field_energy,
                local_loopback,
            } => {
                let valid_codes: Vec<String> = if country_codes.iter().any(|c| c == "ALL") {
                    vec!["ALL".to_string()]
                } else {
                    country_codes
                        .into_iter()
                        .map(|c| c.trim().to_ascii_uppercase())
                        .filter(|c| country_name_zh_fast(c).is_some())
                        .collect()
                };
                self.country_list = valid_codes;
                self.is_global_send_enabled = !self.country_list.is_empty();
                self.is_field_energy_mode = field_energy;
                self.is_local_loopback_enabled = local_loopback;
                if !field_energy {
                    self.field_broadcast_count = 0;
                }
                if !local_loopback {
                    self.loopback_count = 0;
                }
                self.is_region_selector_open = false;
                self.region_search_query.clear();
            }
            UiCommand::SubmitComposer => {
                if self.is_dharma_composer_mode {
                    self.request_real_broadcast(&mut effects);
                } else {
                    let question = self.composer_text.trim().to_string();
                    if !question.is_empty() && !self.is_ai_generating {
                        if !self.authenticated {
                            self.toast_message =
                                Some("请先登录 Fabushi 账号后再使用 AI 问答。".to_string());
                            return effects;
                        }
                        self.composer_text.clear();
                        let msg_id = format!("u_{}", self.now_ms as i64);
                        self.ai_messages.push(AiChatMessage {
                            id: msg_id,
                            text: question.clone(),
                            is_user: true,
                            is_error: false,
                            created_at_ms: self.now_ms as i64,
                        });
                        self.is_ai_generating = true;
                        let history = self
                            .ai_messages
                            .iter()
                            .rev()
                            .take(6)
                            .cloned()
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                        effects.push(HttpActionEffect::SendAiChat {
                            message: question,
                            history,
                        });
                    }
                }
            }
            UiCommand::StopTransfer => {
                let active_id = self
                    .transfer_session
                    .as_ref()
                    .filter(|s| matches!(s.status.as_str(), "uploading" | "committing"))
                    .map(|s| s.session_id.clone());
                self.is_transferring = false;
                self.is_preparing_send = false;
                self.current_country_progress = 0.0;
                self.is_current_material_completed = false;
                self.globe_scene.clear_beams();
                if let Some(ref mut sess) = self.transfer_session {
                    if matches!(sess.status.as_str(), "uploading" | "committing") {
                        sess.status = "cancelled".to_string();
                    }
                }
                effects.push(HttpActionEffect::CancelRealBroadcast {
                    session_id: active_id,
                });
            }
            UiCommand::StopAiGeneration => {
                self.is_ai_generating = false;
            }
            UiCommand::OpenLeaderboard { open } => {
                self.is_leaderboard_open = open;
                if open {
                    effects.push(HttpActionEffect::FetchLeaderboard {
                        kind: "global".to_string(),
                    });
                } else {
                    self.selected_leaderboard_username = None;
                }
            }
            UiCommand::RefreshLeaderboard => {
                effects.push(HttpActionEffect::FetchLeaderboard {
                    kind: "global".to_string(),
                });
            }
            UiCommand::SelectLeaderboardUser { username } => {
                self.selected_leaderboard_username = username;
            }
            UiCommand::ToggleFollow { target_username } => {
                if !self.authenticated {
                    self.toast_message = Some("请先登录 Fabushi 账号后再关注道友。".to_string());
                } else {
                    effects.push(HttpActionEffect::ToggleFollow { target_username });
                }
            }
            UiCommand::OpenPracticeLeaderboard { open } => {
                self.is_practice_leaderboard_open = open;
                if open {
                    effects.push(HttpActionEffect::FetchLeaderboard {
                        kind: "practice".to_string(),
                    });
                }
            }
            UiCommand::OpenPracticeSelector { open } => {
                self.is_practice_selector_open = open;
            }
            UiCommand::SelectAndLockPractice { title } => {
                let clean = title.trim().to_string();
                if self.locked_practice.is_some() {
                    self.toast_message = Some("功课已锁定，一门深入，长时熏修".to_string());
                    self.is_practice_selector_open = false;
                } else if !clean.is_empty() {
                    let sutra_opt = sutra_by_title(&clean);
                    let practice = LockedPractice {
                        title: clean.clone(),
                        category: sutra_opt
                            .map(|s| s.category.clone())
                            .unwrap_or_else(|| "自选功课".to_string()),
                        file_path: sutra_opt
                            .map(|s| format!("sutra:{}", s.id))
                            .unwrap_or_else(|| format!("manual:{clean}")),
                        selected_at_ms: self.now_ms as i64,
                        is_locked: true,
                    };
                    self.locked_practice = Some(practice.clone());
                    self.profile.locked_practice_title = Some(clean.clone());
                    self.is_practice_selector_open = false;
                    self.toast_message = Some(format!("已选定功课：{clean}"));
                    if self.authenticated {
                        effects.push(HttpActionEffect::UpdateProfile {
                            display_name: None,
                            bio: None,
                            locked_practice: Some(practice),
                            locale: None,
                        });
                    }
                    self.sync_summary_effect(&mut effects);
                }
            }
            UiCommand::OpenSutraReader { open, title } => {
                self.is_sutra_reader_open = open;
                if open {
                    let target_title = title
                        .or_else(|| self.locked_practice.as_ref().map(|p| p.title.clone()))
                        .unwrap_or_else(|| "金刚经".to_string());
                    if let Some(sutra) = sutra_by_title(&target_title) {
                        self.reader_title = sutra.title.clone();
                        self.reader_category = sutra.category.clone();
                        self.reader_content = sutra.content.clone();
                    } else {
                        self.reader_title = target_title.clone();
                        self.reader_category = "自选功课".to_string();
                        self.reader_content = format!("南无本师释迦牟尼佛 · 专修《{target_title}》");
                    }
                }
            }
            UiCommand::StartPracticeSession => {
                if !self.is_in_session {
                    if self.locked_practice.is_none() {
                        self.toast_message = Some("请先选择一门深入的修行功课".to_string());
                        self.is_practice_selector_open = true;
                    } else {
                        self.is_in_session = true;
                        self.is_paused = false;
                        self.session_elapsed_secs = 0.0;
                        self.session_start_ms = self.now_ms as i64;
                        self.chant_count = 0;
                        self.undo_stack_depth = 0;
                        self.zen_scene.is_burning = true;
                        self.zen_scene.incense_progress = 0.0;
                        let unlocked = self
                            .achievement_system
                            .on_session_start(self.now_ms, self.tz_offset_minutes);
                        if let Some(first) = unlocked.into_iter().next() {
                            self.recent_unlocked_achievement = Some(first);
                        }
                        if self.authenticated {
                            effects.push(HttpActionEffect::Heartbeat {
                                activity_type: "zen_room".to_string(),
                            });
                        }
                    }
                }
            }
            UiCommand::PausePracticeSession => {
                if self.is_in_session {
                    self.is_paused = true;
                }
            }
            UiCommand::ResumePracticeSession => {
                if self.is_in_session {
                    self.is_paused = false;
                }
            }
            UiCommand::IncrementChant => {
                if self.is_in_session {
                    self.chant_count = self.chant_count.saturating_add(1);
                    self.undo_stack_depth = self.undo_stack_depth.saturating_add(1);
                }
            }
            UiCommand::UndoChant => {
                if self.is_in_session && self.chant_count > 0 && self.undo_stack_depth > 0 {
                    self.chant_count -= 1;
                    self.undo_stack_depth -= 1;
                }
            }
            UiCommand::ToggleCircumambulation => {
                self.is_circumambulating = !self.is_circumambulating;
                self.zen_scene.auto_rotate = self.is_circumambulating;
            }
            UiCommand::EndPracticeSession => {
                if self.is_in_session {
                    self.is_in_session = false;
                    self.is_paused = false;
                    self.zen_scene.is_burning = false;
                    self.zen_scene.incense_progress = 0.0;

                    let duration_seconds = self.session_elapsed_secs.round() as u64;
                    let duration_minutes = (duration_seconds / 60) as u32;
                    let sutra_title = self
                        .locked_practice
                        .as_ref()
                        .map(|p| p.title.clone())
                        .unwrap_or_else(|| "默认功课".to_string());

                    let unlocked = self.achievement_system.on_session_end(
                        duration_seconds,
                        self.chant_count as u64,
                        &sutra_title,
                        self.now_ms,
                    );
                    if let Some(first) = unlocked.into_iter().next() {
                        self.recent_unlocked_achievement = Some(first);
                    }

                    self.pending_reflection = Some(PendingReflectionSession {
                        sutra: sutra_title,
                        duration_seconds,
                        duration_minutes,
                        chant_count: self.chant_count,
                        start_time_ms: self.session_start_ms,
                        end_time_ms: self.now_ms as i64,
                    });
                    self.is_reflection_open = true;
                }
            }
            UiCommand::SaveReflection { notes } => {
                if let Some(pending) = self.pending_reflection.take() {
                    self.is_reflection_open = false;
                    let clean_notes = notes.trim();
                    let notes_opt = if clean_notes.is_empty() {
                        None
                    } else {
                        Some(clean_notes.to_string())
                    };
                    effects.push(HttpActionEffect::SavePracticeSession {
                        sutra: pending.sutra,
                        duration_minutes: pending.duration_minutes,
                        chant_count: pending.chant_count,
                        start_time_ms: pending.start_time_ms,
                        end_time_ms: pending.end_time_ms,
                        notes: notes_opt,
                    });
                    self.sync_summary_effect(&mut effects);
                }
            }
            UiCommand::SkipReflection => {
                if let Some(pending) = self.pending_reflection.take() {
                    self.is_reflection_open = false;
                    effects.push(HttpActionEffect::SavePracticeSession {
                        sutra: pending.sutra,
                        duration_minutes: pending.duration_minutes,
                        chant_count: pending.chant_count,
                        start_time_ms: pending.start_time_ms,
                        end_time_ms: pending.end_time_ms,
                        notes: None,
                    });
                    self.sync_summary_effect(&mut effects);
                }
            }
            UiCommand::DismissAchievementPopup => {
                self.recent_unlocked_achievement = None;
            }
            UiCommand::OpenPracticeRecords { open } => {
                self.is_practice_records_open = open;
            }
            UiCommand::AddPracticeRecord {
                sutra_name,
                chant_count,
                duration_minutes,
                record_date,
                local_time,
                notes,
            } => {
                let clean = sutra_name.trim().to_string();
                if !clean.is_empty() {
                    effects.push(HttpActionEffect::CreatePracticeRecord {
                        sutra_name: clean,
                        chant_count,
                        duration_minutes,
                        record_date,
                        local_time,
                        notes,
                    });
                }
            }
            UiCommand::UpdatePracticeRecord {
                id,
                sutra_name,
                chant_count,
                duration_minutes,
                record_date,
                local_time,
                notes,
            } => {
                effects.push(HttpActionEffect::UpdatePracticeRecord {
                    id,
                    sutra_name,
                    chant_count,
                    duration_minutes,
                    record_date,
                    local_time,
                    notes,
                });
            }
            UiCommand::DeletePracticeRecord { id } => {
                self.practice_records.retain(|r| r.id != id);
                effects.push(HttpActionEffect::DeletePracticeRecord { id });
            }
            UiCommand::OpenMembership { open } => {
                self.is_membership_open = open;
                if open {
                    effects.push(HttpActionEffect::FetchPaymentPlans);
                }
            }
            UiCommand::UnlockMembership { plan } => {
                // Strictly fail-closed: NEVER flip `is_vip` locally. Initiate a real payment order.
                if !self.authenticated {
                    self.toast_message =
                        Some("请先登录 Fabushi 账号后再发起会员或护持支付。".to_string());
                } else {
                    let sku_id = normalize_payment_sku_id(&plan);
                    effects.push(HttpActionEffect::CreatePaymentOrder {
                        sku_id,
                        currency: None,
                        preferred_rail: None,
                    });
                }
            }
            UiCommand::OpenEditProfile { open } => {
                self.is_edit_profile_open = open;
            }
            UiCommand::UpdateProfile { display_name, bio } => {
                if !self.authenticated {
                    self.toast_message = Some("请先登录 Fabushi 账号后再编辑资料。".to_string());
                    self.is_edit_profile_open = false;
                } else {
                    let clean_name = display_name.trim().to_string();
                    if !clean_name.is_empty() {
                        self.profile.display_name = clean_name;
                    }
                    self.profile.bio = bio.trim().to_string();
                    self.is_edit_profile_open = false;
                    effects.push(HttpActionEffect::UpdateProfile {
                        display_name: Some(self.profile.display_name.clone()),
                        bio: Some(self.profile.bio.clone()),
                        locked_practice: None,
                        locale: None,
                    });
                }
            }
            UiCommand::ClearToast => {
                self.toast_message = None;
            }
            UiCommand::AuthSessionUpdated {
                mut profile,
                openid,
            } => {
                profile.authenticated = true;
                if !openid.trim().is_empty() {
                    profile.openid = openid;
                }
                self.authenticated = true;
                self.locale = LocaleCode::from_str_lossy(&profile.locale);
                self.profile = profile;
                if let Some(title) = self.profile.locked_practice_title.clone() {
                    if self.locked_practice.is_none() && !title.trim().is_empty() {
                        let sutra_opt = sutra_by_title(&title);
                        self.locked_practice = Some(LockedPractice {
                            title: title.clone(),
                            category: sutra_opt
                                .map(|s| s.category.clone())
                                .unwrap_or_else(|| "自选功课".to_string()),
                            file_path: sutra_opt
                                .map(|s| format!("sutra:{}", s.id))
                                .unwrap_or_else(|| format!("manual:{title}")),
                            selected_at_ms: self.now_ms as i64,
                            is_locked: true,
                        });
                    }
                }
                if !self.can_use_3d() {
                    self.home_render_mode = RenderMode::TwoD;
                    self.zen_render_mode = RenderMode::TwoD;
                }
            }
            UiCommand::AuthSignedOut => {
                self.authenticated = false;
                self.profile = UserProfileDto::default();
                self.active_payment_order = None;
                self.home_render_mode = RenderMode::TwoD;
                self.zen_render_mode = RenderMode::TwoD;
                self.clear_transfer_session_counters();
                self.toast_message = Some("已退出 Fabushi 账号".to_string());
            }
            UiCommand::TransferSessionStarted {
                session_id,
                content_title,
                content_kind,
                target_countries,
                total_bytes,
                chunk_size_bytes,
                total_chunks,
            } => {
                self.is_preparing_send = false;
                self.is_transferring = true;
                self.is_current_material_completed = false;
                self.current_country_progress = 0.0;
                self.current_sending_scripture = content_title.clone();
                self.global_data_sent_bytes = 0;
                self.global_sent_count = 0;
                self.loopback_count = 0;
                self.field_broadcast_count = 0;
                self.transfer_targets = if target_countries.is_empty() {
                    Vec::new()
                } else {
                    self.resolve_transfer_targets_for(&target_countries)
                };
                self.current_sending_country = self
                    .transfer_targets
                    .first()
                    .map(|t| t.name_zh.clone())
                    .unwrap_or_else(|| {
                        match (self.is_local_loopback_enabled, self.is_field_energy_mode) {
                            (true, true) => "本地转经轮 · 本地场能".to_string(),
                            (true, false) => "本地转经轮".to_string(),
                            (false, true) => "本地场能".to_string(),
                            (false, false) => "全球直发".to_string(),
                        }
                    });
                self.transfer_session = Some(TransferSessionState {
                    session_id,
                    content_title,
                    content_kind,
                    target_countries,
                    total_bytes,
                    uploaded_bytes: 0,
                    chunk_size_bytes,
                    chunks_acked: 0,
                    total_chunks,
                    progress: 0.0,
                    throughput_bps: 0,
                    sha256: None,
                    delivered_nodes: Vec::new(),
                    status: "uploading".to_string(),
                    error: None,
                });
                if !self.transfer_targets.is_empty() {
                    self.spawn_visual_beam_for_chunk(0, 1150.0);
                }
            }
            UiCommand::TransferChunkAcked {
                session_id,
                chunk_index,
                chunk_bytes: _,
                received_bytes,
                total_bytes,
                throughput_bps,
                country_code,
                beam_duration_ms,
            } => {
                let Some(ref mut sess) = self.transfer_session else {
                    return effects;
                };
                if sess.session_id != session_id {
                    return effects;
                }
                let denom = total_bytes.max(sess.total_bytes).max(1);
                let progress = (received_bytes as f64 / denom as f64).clamp(0.0, 1.0);
                sess.uploaded_bytes = received_bytes;
                sess.total_bytes = denom;
                sess.chunks_acked = chunk_index.saturating_add(1);
                sess.progress = progress;
                sess.throughput_bps = throughput_bps;
                sess.status = if received_bytes >= denom {
                    "committing".to_string()
                } else {
                    "uploading".to_string()
                };
                self.current_country_progress = progress;
                self.global_data_sent_bytes = received_bytes;
                self.global_sent_count = sess.chunks_acked as u64;
                let dur = beam_duration_ms
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(450.0, 2600.0))
                    .unwrap_or(1150.0);
                if let Some(code) = country_code
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.spawn_visual_beam_for_country(code, chunk_index as usize, dur);
                } else {
                    self.spawn_visual_beam_for_chunk(chunk_index as usize, dur);
                }
            }
            UiCommand::TransferLocalProgress {
                session_id,
                loopback_rounds,
                field_pulses,
                bytes_delta,
                throughput_bps,
                label,
            } => {
                let Some(ref mut sess) = self.transfer_session else {
                    return effects;
                };
                if sess.session_id != session_id {
                    return effects;
                }
                self.loopback_count = self.loopback_count.saturating_add(loopback_rounds);
                self.field_broadcast_count =
                    self.field_broadcast_count.saturating_add(field_pulses);
                if bytes_delta > 0 {
                    sess.uploaded_bytes = sess.uploaded_bytes.saturating_add(bytes_delta);
                    self.global_data_sent_bytes =
                        self.global_data_sent_bytes.max(sess.uploaded_bytes);
                }
                if throughput_bps > 0 {
                    sess.throughput_bps = throughput_bps;
                }
                if self.transfer_targets.is_empty() {
                    let denom = sess.total_bytes.max(sess.uploaded_bytes).max(1);
                    let progress = (sess.uploaded_bytes as f64 / denom as f64).clamp(0.0, 1.0);
                    sess.progress = progress;
                    self.current_country_progress = progress;
                    if let Some(lbl) = label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        self.current_sending_country = lbl.to_string();
                    }
                }
            }
            UiCommand::TransferCompleted {
                session_id,
                verified_bytes,
                sha256,
                delivered_nodes,
                total_transfer_bytes,
                total_transfer_count,
                leaderboard,
            } => {
                let title = self
                    .transfer_session
                    .as_ref()
                    .map(|s| s.content_title.clone())
                    .unwrap_or_else(|| self.current_sending_scripture.clone());
                if let Some(ref mut sess) = self.transfer_session {
                    if sess.session_id == session_id || sess.session_id.is_empty() {
                        sess.uploaded_bytes = verified_bytes;
                        sess.progress = 1.0;
                        sess.sha256 = Some(sha256.clone());
                        sess.delivered_nodes = delivered_nodes.clone();
                        sess.status = "completed".to_string();
                        sess.error = None;
                    }
                }
                self.is_preparing_send = false;
                self.is_transferring = false;
                self.is_current_material_completed = true;
                self.current_country_progress = 1.0;
                self.global_data_sent_bytes = verified_bytes;
                let country_count = delivered_nodes
                    .iter()
                    .filter(|n| country_name_zh_fast(n).is_some())
                    .count();
                self.global_sent_count = country_count as u64;
                self.last_verified_sha256 = Some(sha256.clone());
                self.profile.total_transfer_bytes = total_transfer_bytes;
                self.profile.total_transfer_count = total_transfer_count;
                if let Some(entries) = leaderboard {
                    self.leaderboard = entries;
                }
                self.globe_scene.clear_beams();
                let short_sha: String = sha256.chars().take(12).collect();
                let mut parts: Vec<String> = Vec::new();
                if country_count > 0 {
                    parts.push(format!("送达 {country_count} 个国家/地区"));
                }
                if self.loopback_count > 0 {
                    parts.push(format!("转经轮 {} 圈", self.loopback_count));
                }
                if self.field_broadcast_count > 0 {
                    parts.push(format!("场能 {} 次", self.field_broadcast_count));
                }
                let detail = if parts.is_empty() {
                    "已校验完成".to_string()
                } else {
                    parts.join(" · ")
                };
                self.toast_message = Some(format!(
                    "✅ 已完成法布施《{title}》 · {} · SHA-256 {short_sha}… · {detail}",
                    format_file_size(verified_bytes),
                ));
                self.sync_summary_effect(&mut effects);
            }
            UiCommand::TransferFailed { session_id, error } => {
                if let Some(ref mut sess) = self.transfer_session {
                    if session_id.as_deref().is_none_or(|id| id == sess.session_id) {
                        sess.status = "failed".to_string();
                        sess.error = Some(error.clone());
                    }
                }
                self.is_preparing_send = false;
                self.is_transferring = false;
                self.is_current_material_completed = false;
                self.globe_scene.clear_beams();
                self.toast_message = Some(format!("传输失败：{error}"));
            }
            UiCommand::TransferCancelled { session_id } => {
                if let Some(ref mut sess) = self.transfer_session {
                    if session_id.as_deref().is_none_or(|id| id == sess.session_id) {
                        sess.status = "cancelled".to_string();
                    }
                }
                self.is_preparing_send = false;
                self.is_transferring = false;
                self.is_current_material_completed = false;
                self.current_country_progress = 0.0;
                self.globe_scene.clear_beams();
                self.toast_message = Some("已取消传输（未计入未校验字节）".to_string());
            }
            UiCommand::NodesLoaded { nodes } => {
                self.nodes = nodes;
            }
            UiCommand::PlansLoaded { plans } => {
                if !plans.is_empty() {
                    self.payment_plans = plans;
                }
            }
            UiCommand::PaymentOrderCreated { order } => {
                self.active_payment_order = Some(order);
            }
            UiCommand::PaymentVerified { order, mut profile } => {
                profile.authenticated = true;
                self.authenticated = true;
                self.active_payment_order = Some(order);
                self.profile = profile;
                self.is_membership_open = false;
                self.toast_message = Some("✅ 支付已核验，权益已生效".to_string());
                self.sync_summary_effect(&mut effects);
            }
            UiCommand::PaymentFailed { order_id, error } => {
                if let Some(ref mut ord) = self.active_payment_order {
                    if order_id.as_deref().is_none_or(|id| id == ord.order_id) {
                        ord.status = "failed".to_string();
                    }
                }
                self.toast_message = Some(error);
            }
        }

        effects
    }

    pub fn dispatch(&mut self, cmd: UiCommand) -> DispatchResult {
        let effects = self.dispatch_logic_only(cmd);
        self.render_result(effects)
    }

    /// Zero-snapshot fast path for high-frequency transfer progress commands
    /// (`TransferChunkAcked` and `TransferLocalProgress`). Updates counters, progress,
    /// current country, and visual beams in place while skipping the 250-country
    /// `ViewModelSnapshot` clone and `Vec<CanvasDrawCmd>` generation.
    pub fn apply_progress_command(&mut self, cmd: UiCommand) -> bool {
        match cmd {
            progress @ (UiCommand::TransferChunkAcked { .. }
            | UiCommand::TransferLocalProgress { .. }) => {
                let _ = self.dispatch_logic_only(progress);
                true
            }
            _ => false,
        }
    }

    /// Advances visual scene motion & Zen Room timer without fabricating transfer progress.
    /// Transfer progress ONLY advances via real server-acknowledged `TransferChunkAcked` / `TransferCompleted`.
    pub fn tick_logic_only(
        &mut self,
        dt_ms: f64,
        now_ms: f64,
        viewport_w: f64,
        viewport_h: f64,
        advance_visual: bool,
    ) -> Vec<HttpActionEffect> {
        self.now_ms = now_ms;
        if viewport_w > 0.0 && viewport_h > 0.0 {
            self.last_viewport_w = viewport_w;
            self.last_viewport_h = viewport_h;
        }
        let effects = Vec::new();

        match self.active_tab {
            AppTab::Home => {
                if advance_visual {
                    self.globe_scene.advance(dt_ms, now_ms);
                }
            }
            AppTab::ZenRoom => {
                if advance_visual {
                    self.zen_scene.advance(dt_ms);
                }
                if self.is_in_session && !self.is_paused {
                    self.session_elapsed_secs += (dt_ms / 1000.0).clamp(0.0, 2.0);
                    self.zen_scene.is_burning = true;
                    self.zen_scene.incense_progress =
                        (self.session_elapsed_secs / 7200.0).clamp(0.0, 1.0);
                }
            }
            AppTab::Profile => {}
        }

        effects
    }

    fn tick_advance(
        &mut self,
        dt_ms: f64,
        now_ms: f64,
        viewport_w: f64,
        viewport_h: f64,
    ) -> Vec<HttpActionEffect> {
        self.tick_logic_only(dt_ms, now_ms, viewport_w, viewport_h, true)
    }

    pub fn has_active_scene_animation(&self) -> bool {
        match self.active_tab {
            AppTab::Home => {
                self.is_transferring
                    || self.is_preparing_send
                    || !self.globe_scene.beams.is_empty()
                    || self.globe_scene.focus_target_lon_deg.is_some()
                    || self.globe_scene.is_dragging
            }
            AppTab::ZenRoom => {
                (self.is_in_session && !self.is_paused)
                    || self.zen_scene.is_burning
                    || self.is_circumambulating
                    || self.zen_scene.auto_rotate
                    || self.zen_scene.is_dragging
                    || self.zen_scene.buddha_rot_y.abs() > 0.001
            }
            AppTab::Profile => false,
        }
    }

    pub fn live_metrics(&self) -> LiveMetricsSnapshot {
        let total_secs = self.session_elapsed_secs.floor() as u64;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        let (verified_bytes_sent, total_bytes_to_send, transfer_throughput_bps, chunks_acked, total_chunks) =
            if let Some(ref s) = self.transfer_session {
                (
                    s.uploaded_bytes,
                    s.total_bytes,
                    s.throughput_bps,
                    s.chunks_acked,
                    s.total_chunks,
                )
            } else {
                (self.global_data_sent_bytes, 0, 0, 0, 0)
            };
        LiveMetricsSnapshot {
            active_tab: self.active_tab,
            authenticated: self.authenticated,
            home_render_mode: self.home_render_mode,
            zen_render_mode: self.zen_render_mode,
            can_use_3d: self.can_use_3d(),
            online_global_sending_count: self.online_global_sending_count,
            online_zen_room_count: self.online_zen_room_count,
            is_transferring: self.is_transferring,
            is_current_material_completed: self.is_current_material_completed,
            current_sending_scripture: self.current_sending_scripture.clone(),
            current_sending_country: self.current_sending_country.clone(),
            current_country_progress: (self.current_country_progress * 1000.0).round() * 0.001,
            global_sent_count: self.global_sent_count,
            global_data_sent_formatted: format_leaderboard_bytes(self.global_data_sent_bytes),
            verified_bytes_sent,
            total_bytes_to_send,
            transfer_throughput_bps,
            transfer_chunks_acked: chunks_acked,
            transfer_total_chunks: total_chunks,
            last_verified_sha256: self.last_verified_sha256.clone(),
            is_looping: self.is_looping,
            loop_count: self.loop_count,
            is_field_energy_mode: self.is_field_energy_mode,
            field_broadcast_count: self.field_broadcast_count,
            is_local_loopback_enabled: self.is_local_loopback_enabled,
            loopback_count: self.loopback_count,
            is_in_session: self.is_in_session,
            is_paused: self.is_paused,
            session_elapsed_secs: total_secs,
            session_duration_formatted: format!("{mins:02}:{secs:02}"),
            chant_count: self.chant_count,
            is_circumambulating: self.is_circumambulating,
            incense_progress: (self.zen_scene.incense_progress * 1000.0).round() * 0.001,
            globe_rot_lon_deg: (self.globe_scene.rotation_lon_deg * 1000.0).round() * 0.001,
            total_transfer_bytes: self.profile.total_transfer_bytes,
            total_transfer_count: self.profile.total_transfer_count,
            has_active_animation: self.has_active_scene_animation(),
        }
    }

    pub fn live_metrics_snapshot(&self) -> LiveMetricsSnapshot {
        self.live_metrics()
    }

    pub fn tick(
        &mut self,
        dt_ms: f64,
        now_ms: f64,
        viewport_w: f64,
        viewport_h: f64,
    ) -> DispatchResult {
        let effects = self.tick_advance(dt_ms, now_ms, viewport_w, viewport_h);
        self.render_result(effects)
    }

    pub fn tick_frame(
        &mut self,
        dt_ms: f64,
        now_ms: f64,
        viewport_w: f64,
        viewport_h: f64,
    ) -> FrameTickResult {
        let effects = self.tick_advance(dt_ms, now_ms, viewport_w, viewport_h);
        FrameTickResult {
            live_metrics: self.live_metrics(),
            draw_commands: self.render_scene(self.last_viewport_w, self.last_viewport_h),
            effects,
            toast_message: self.toast_message.clone(),
        }
    }

    pub fn apply_http_effect_logic_only(
        &mut self,
        payload: HttpResponsePayload,
    ) -> Vec<HttpActionEffect> {
        let mut effects = Vec::new();
        match payload {
            HttpResponsePayload::Bootstrap {
                authenticated,
                mut profile,
                locked_practice,
                leaderboard,
                practice_leaderboard,
                practice_records,
                practice_stats,
                unlocked_achievement_ids,
                online_global_sending_count,
                online_zen_room_count,
                nodes,
                payment_plans,
            } => {
                let is_auth = authenticated || profile.authenticated || !profile.openid.is_empty();
                profile.authenticated = is_auth;
                self.authenticated = is_auth;
                if !profile.locale.trim().is_empty() {
                    self.locale = LocaleCode::from_str_lossy(&profile.locale);
                }
                self.profile = profile;
                if !self.can_use_3d() {
                    self.home_render_mode = RenderMode::TwoD;
                    self.zen_render_mode = RenderMode::TwoD;
                }
                if let Some(lp) = locked_practice {
                    self.locked_practice = Some(lp);
                } else if let Some(title) = &self.profile.locked_practice_title {
                    let sutra_opt = sutra_by_title(title);
                    self.locked_practice = Some(LockedPractice {
                        title: title.clone(),
                        category: sutra_opt
                            .map(|s| s.category.clone())
                            .unwrap_or_else(|| "自选功课".to_string()),
                        file_path: sutra_opt
                            .map(|s| format!("sutra:{}", s.id))
                            .unwrap_or_else(|| format!("manual:{title}")),
                        selected_at_ms: self.now_ms as i64,
                        is_locked: true,
                    });
                }
                self.leaderboard = leaderboard;
                self.practice_leaderboard = practice_leaderboard;
                self.practice_records = practice_records;
                self.practice_stats = practice_stats;
                self.achievement_system = AchievementSystem::from_persisted(
                    self.profile.total_practice_sessions,
                    self.profile.total_practice_minutes,
                    self.profile.total_practice_chants,
                    self.profile.consecutive_days,
                    None,
                    unlocked_achievement_ids,
                );
                self.online_global_sending_count = online_global_sending_count;
                self.online_zen_room_count = online_zen_room_count;
                if !nodes.is_empty() {
                    self.nodes = nodes;
                }
                if !payment_plans.is_empty() {
                    self.payment_plans = payment_plans;
                }
            }
            HttpResponsePayload::AuthSession { mut profile } => {
                profile.authenticated = true;
                self.authenticated = true;
                self.locale = LocaleCode::from_str_lossy(&profile.locale);
                self.profile = profile;
            }
            HttpResponsePayload::NodesLoaded { nodes } => {
                self.nodes = nodes;
            }
            HttpResponsePayload::PlansLoaded { plans } => {
                if !plans.is_empty() {
                    self.payment_plans = plans;
                }
            }
            HttpResponsePayload::PaymentOrderCreated { order } => {
                self.active_payment_order = Some(order);
            }
            HttpResponsePayload::PaymentVerified { order, mut profile } => {
                profile.authenticated = true;
                self.authenticated = true;
                self.active_payment_order = Some(order);
                self.profile = profile;
                self.is_membership_open = false;
                self.toast_message = Some("✅ 支付已核验，权益已生效".to_string());
                self.sync_summary_effect(&mut effects);
            }
            HttpResponsePayload::TransferRecorded {
                total_transfer_bytes,
                total_transfer_count,
                leaderboard,
            } => {
                self.profile.total_transfer_bytes = total_transfer_bytes;
                self.profile.total_transfer_count = total_transfer_count;
                if let Some(entries) = leaderboard {
                    self.leaderboard = entries;
                }
                self.sync_summary_effect(&mut effects);
            }
            HttpResponsePayload::PracticeSessionSaved {
                record,
                practice_stats,
                profile,
                synced_to_cloud,
            } => {
                self.practice_records.insert(0, record);
                self.practice_stats = practice_stats;
                self.profile = profile;
                self.toast_message = Some(if synced_to_cloud {
                    "修行记录已同步到云端".to_string()
                } else {
                    "修行记录已保存至本机（待联网同步）".to_string()
                });
                self.sync_summary_effect(&mut effects);
            }
            HttpResponsePayload::PracticeRecordsRefreshed {
                practice_records,
                practice_stats,
            } => {
                self.practice_records = practice_records;
                self.practice_stats = practice_stats;
            }
            HttpResponsePayload::ProfileUpdated {
                profile,
                locked_practice,
            } => {
                self.profile = profile;
                if let Some(lp) = locked_practice {
                    self.locked_practice = Some(lp);
                }
            }
            HttpResponsePayload::MembershipActivated { profile } => {
                self.profile = profile;
            }
            HttpResponsePayload::FollowToggled {
                target_username,
                is_following,
                follower_count,
            } => {
                for list in [&mut self.leaderboard, &mut self.practice_leaderboard] {
                    if let Some(entry) = list.iter_mut().find(|e| e.username == target_username) {
                        entry.is_following = is_following;
                        entry.follower_count = follower_count;
                    }
                }
            }
            HttpResponsePayload::LeaderboardFetched { kind, entries } => {
                if kind == "practice" {
                    self.practice_leaderboard = entries;
                } else {
                    self.leaderboard = entries;
                }
            }
            HttpResponsePayload::HeartbeatAck {
                activity_type,
                online_count,
            } => {
                if activity_type == "zen_room" {
                    self.online_zen_room_count = online_count;
                } else {
                    self.online_global_sending_count = online_count;
                }
            }
            HttpResponsePayload::AiChatReply { reply } => {
                self.is_ai_generating = false;
                self.ai_messages.push(AiChatMessage {
                    id: format!("a_{}", self.now_ms as i64),
                    text: reply,
                    is_user: false,
                    is_error: false,
                    created_at_ms: self.now_ms as i64,
                });
            }
            HttpResponsePayload::AiChatUnavailable { message } => {
                self.is_ai_generating = false;
                self.ai_messages.push(AiChatMessage {
                    id: format!("e_{}", self.now_ms as i64),
                    text: message.clone(),
                    is_user: false,
                    is_error: true,
                    created_at_ms: self.now_ms as i64,
                });
                self.toast_message = Some(message);
            }
            HttpResponsePayload::Error { message } => {
                self.is_ai_generating = false;
                self.is_preparing_send = false;
                self.toast_message = Some(message);
            }
        }

        effects
    }

    pub fn apply_http_effect(&mut self, payload: HttpResponsePayload) -> DispatchResult {
        let effects = self.apply_http_effect_logic_only(payload);
        self.render_result(effects)
    }

    fn extract_custom_dharma_title(text: &str) -> String {
        let head: String = text.chars().take(120).collect();
        if let Some(start) = head.find('《') {
            let rest = &head[start + '《'.len_utf8()..];
            if let Some(end) = rest.find('》') {
                let inner = rest[..end].trim();
                if !inner.is_empty() && inner.chars().count() <= 32 {
                    return inner.to_string();
                }
            }
        }
        let first_line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(text);
        let mut chars = first_line.chars();
        let snippet: String = chars.by_ref().take(24).collect();
        let trimmed = snippet
            .trim_matches(|c: char| {
                matches!(c, '《' | '》' | '「' | '」' | '【' | '】' | '"' | '\'')
            })
            .trim();
        if trimmed.is_empty() {
            "法布施".to_string()
        } else if chars.next().is_some() {
            format!("{trimmed}…")
        } else {
            trimmed.to_string()
        }
    }

    fn cap_preview_text(text: &str, max_chars: usize) -> String {
        let mut chars = text.chars();
        let head: String = chars.by_ref().take(max_chars).collect();
        if chars.next().is_some() {
            format!("{head}…")
        } else {
            head
        }
    }

    fn request_real_broadcast(&mut self, effects: &mut Vec<HttpActionEffect>) {
        let text = self.composer_text.trim().to_string();
        if !text.is_empty() {
            let is_url = text.starts_with("http://") || text.starts_with("https://");
            let kind = if is_url { "链接" } else { "文本" };
            let title = if is_url {
                Self::cap_preview_text(&text, 60)
            } else {
                Self::extract_custom_dharma_title(&text)
            };
            let text_bytes = text.len() as u64;
            let text_chars = text.chars().count();
            let preview_text = Self::cap_preview_text(&text, 4096);
            self.selected_content = Some(SelectedDharmaContent {
                kind: kind.to_string(),
                title,
                subtitle: format!("{text_chars} 字 · {}", format_file_size(text_bytes)),
                preview_text,
                source_url: if is_url { Some(text) } else { None },
                size_bytes: text_bytes,
            });
            self.composer_text.clear();
        }

        let Some(content) = self.selected_content.clone() else {
            self.toast_message =
                Some("请输入要法布施的文字或链接，或点 + 选择内置经典与本机文件。".to_string());
            return;
        };

        if content.size_bytes == 0 {
            self.toast_message = Some("无法发送 0 字节的空内容。".to_string());
            return;
        }

        let has_global = self.is_global_send_enabled && !self.country_list.is_empty();
        if !has_global && !self.is_field_energy_mode && !self.is_local_loopback_enabled {
            self.toast_message =
                Some("请先选择全球/指定国家、本地转经轮或本地场能模式。".to_string());
            return;
        }

        let target_countries: Vec<String> = if !has_global {
            Vec::new()
        } else if self.country_list.iter().any(|c| c == "ALL") {
            vec!["ALL".to_string()]
        } else {
            self.country_list.clone()
        };

        self.is_preparing_send = true;
        self.is_transferring = false;
        self.current_sending_scripture = content.title.clone();
        self.current_country_progress = 0.0;
        self.is_current_material_completed = false;
        self.loopback_count = 0;
        self.field_broadcast_count = 0;

        effects.push(HttpActionEffect::StartRealBroadcast {
            content_title: content.title,
            content_kind: content.kind,
            target_countries,
            size_bytes: content.size_bytes,
        });
    }

    fn resolve_transfer_targets_for(&self, codes: &[String]) -> Vec<TransferTarget> {
        if codes.is_empty() || codes.iter().any(|c| c == "ALL") {
            let priority_codes = [
                "CN", "TW", "HK", "JP", "KR", "SG", "IN", "TH", "GB", "FR", "DE", "US", "CA", "AU",
                "BR", "RU",
            ];
            let mut list: Vec<TransferTarget> = Vec::with_capacity(all_countries().len());
            for code in priority_codes {
                if let Some(c) = country_by_code(code) {
                    list.push(TransferTarget {
                        name_zh: c.name_zh.clone(),
                        lat: c.latitude,
                        lng: c.longitude,
                    });
                }
            }
            for c in all_countries() {
                if !priority_codes.contains(&c.code.as_str()) {
                    list.push(TransferTarget {
                        name_zh: c.name_zh.clone(),
                        lat: c.latitude,
                        lng: c.longitude,
                    });
                }
            }
            return list;
        }
        codes
            .iter()
            .filter_map(|code| {
                country_by_code(code).map(|c| TransferTarget {
                    name_zh: c.name_zh.clone(),
                    lat: c.latitude,
                    lng: c.longitude,
                })
            })
            .collect()
    }

    fn spawn_visual_beam_for_country(
        &mut self,
        country_code: &str,
        fallback_idx: usize,
        duration_ms: f64,
    ) {
        if let Some(c) = country_by_code(country_code) {
            self.current_sending_country = c.name_zh.clone();
            self.globe_scene.add_beam(
                self.user_lat,
                self.user_lng,
                c.latitude,
                c.longitude,
                Some(c.name_zh.clone()),
                self.now_ms,
                duration_ms,
            );
            return;
        }
        self.spawn_visual_beam_for_chunk(fallback_idx, duration_ms);
    }

    fn spawn_visual_beam_for_chunk(&mut self, chunk_idx: usize, duration_ms: f64) {
        if self.transfer_targets.is_empty() {
            return;
        }
        let target = &self.transfer_targets[chunk_idx % self.transfer_targets.len()];
        self.current_sending_country = target.name_zh.clone();
        self.globe_scene.add_beam(
            self.user_lat,
            self.user_lng,
            target.lat,
            target.lng,
            Some(target.name_zh.clone()),
            self.now_ms,
            duration_ms,
        );
    }

    fn sync_summary_effect(&self, effects: &mut Vec<HttpActionEffect>) {
        let summary = serde_json::json!({
            "authenticated": self.authenticated,
            "openid": self.profile.openid,
            "lockedPractice": self.locked_practice.as_ref().map(|p| &p.title),
            "totalTransferBytes": self.profile.total_transfer_bytes,
            "totalPracticeMinutes": self.profile.total_practice_minutes,
            "totalChants": self.profile.total_practice_chants,
            "isVip": self.profile.is_vip,
            "locale": self.locale.as_str(),
        });
        effects.push(HttpActionEffect::SyncCloudStorage {
            key: "fabushi_summary".to_string(),
            value: summary.to_string(),
        });
    }

    pub fn render_scene(&self, width: f64, height: f64) -> Vec<CanvasDrawCmd> {
        match self.active_tab {
            AppTab::Home => render_home_scene(
                &self.globe_scene,
                width,
                height,
                self.now_ms,
                self.home_render_mode == RenderMode::ThreeD && self.can_use_3d(),
            ),
            AppTab::ZenRoom => render_zen_scene(
                &self.zen_scene,
                width,
                height,
                self.zen_render_mode == RenderMode::ThreeD && self.can_use_3d(),
                !self.zen_scene.is_burning,
                self.locked_practice.as_ref().map(|p| p.title.as_str()),
            ),
            AppTab::Profile => Vec::new(),
        }
    }

    pub fn render_home_frame_lite(&self, width: f64, height: f64) -> Option<HomeFrameLite> {
        if self.active_tab != AppTab::Home {
            return None;
        }
        render_home_frame_lite(
            &self.globe_scene,
            width,
            height,
            self.now_ms,
            self.home_render_mode == RenderMode::ThreeD && self.can_use_3d(),
        )
    }

    pub fn render_zen_frame_lite(&self, width: f64, height: f64) -> Option<ZenFrameLite> {
        if self.active_tab != AppTab::ZenRoom {
            return None;
        }
        render_zen_frame_lite(
            &self.zen_scene,
            width,
            height,
            self.zen_render_mode == RenderMode::ThreeD && self.can_use_3d(),
            !self.zen_scene.is_burning,
            self.locked_practice.as_ref().map(|p| p.title.as_str()),
        )
    }

    pub fn snapshot(&self) -> ViewModelSnapshot {
        let selected_codes: std::collections::HashSet<&str> =
            self.country_list.iter().map(|s| s.as_str()).collect();
        let region_countries: Vec<CountryOptionView> = search_countries(&self.region_search_query)
            .into_iter()
            .map(|c: &CountryNode| CountryOptionView {
                code: c.code.clone(),
                name_zh: c.name_zh.clone(),
                name_en: c.name_en.clone(),
                continent: c.continent.clone(),
                selected: selected_codes.contains(c.code.as_str()),
            })
            .collect();

        let total_secs = self.session_elapsed_secs.floor() as u64;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        let session_duration_formatted = format!("{mins:02}:{secs:02}");

        let selected_leaderboard_entry = self
            .selected_leaderboard_username
            .as_ref()
            .and_then(|uname| self.leaderboard.iter().find(|e| &e.username == uname).cloned());

        let (verified_bytes_sent, total_bytes_to_send, transfer_throughput_bps, chunks_acked, total_chunks) =
            if let Some(ref s) = self.transfer_session {
                (
                    s.uploaded_bytes,
                    s.total_bytes,
                    s.throughput_bps,
                    s.chunks_acked,
                    s.total_chunks,
                )
            } else {
                (self.global_data_sent_bytes, 0, 0, 0, 0)
            };

        ViewModelSnapshot {
            active_tab: self.active_tab,
            locale: self.locale,
            strings: LocalizedStrings::for_locale(self.locale),
            authenticated: self.authenticated,
            home_render_mode: self.home_render_mode,
            zen_render_mode: self.zen_render_mode,
            can_use_3d: self.can_use_3d(),
            online_global_sending_count: self.online_global_sending_count,
            online_zen_room_count: self.online_zen_room_count,
            is_dharma_composer_mode: self.is_dharma_composer_mode,
            is_plus_menu_open: self.is_plus_menu_open,
            composer_text: self.composer_text.clone(),
            is_ai_generating: self.is_ai_generating,
            ai_messages: self.ai_messages.clone(),
            region_summary: self.region_summary(),
            country_list: self.country_list.clone(),
            is_global_send_enabled: self.is_global_send_enabled,
            is_looping: self.is_looping,
            is_field_energy_mode: self.is_field_energy_mode,
            is_local_loopback_enabled: self.is_local_loopback_enabled,
            selected_content: self.selected_content.clone(),
            is_preparing_send: self.is_preparing_send,
            is_transferring: self.is_transferring,
            current_sending_scripture: self.current_sending_scripture.clone(),
            current_sending_country: self.current_sending_country.clone(),
            current_country_progress: self.current_country_progress,
            is_current_material_completed: self.is_current_material_completed,
            global_sent_count: self.global_sent_count,
            global_data_sent_formatted: format_leaderboard_bytes(self.global_data_sent_bytes),
            verified_bytes_sent,
            total_bytes_to_send,
            transfer_throughput_bps,
            transfer_chunks_acked: chunks_acked,
            transfer_total_chunks: total_chunks,
            last_verified_sha256: self.last_verified_sha256.clone(),
            transfer_session: self.transfer_session.clone(),
            nodes: self.nodes.clone(),
            payment_plans: self.payment_plans.clone(),
            active_payment_order: self.active_payment_order.clone(),
            loop_count: self.loop_count,
            loopback_count: self.loopback_count,
            field_broadcast_count: self.field_broadcast_count,
            is_region_selector_open: self.is_region_selector_open,
            region_search_query: self.region_search_query.clone(),
            region_countries,
            is_leaderboard_open: self.is_leaderboard_open,
            leaderboard: self.leaderboard.clone(),
            selected_leaderboard_entry,
            is_practice_leaderboard_open: self.is_practice_leaderboard_open,
            practice_leaderboard: self.practice_leaderboard.clone(),
            locked_practice: self.locked_practice.clone(),
            is_practice_selector_open: self.is_practice_selector_open,
            is_sutra_reader_open: self.is_sutra_reader_open,
            reader_title: self.reader_title.clone(),
            reader_category: self.reader_category.clone(),
            reader_content: self.reader_content.clone(),
            is_in_session: self.is_in_session,
            is_paused: self.is_paused,
            session_elapsed_secs: total_secs,
            session_duration_formatted,
            chant_count: self.chant_count,
            can_undo_chant: self.is_in_session && self.chant_count > 0 && self.undo_stack_depth > 0,
            is_circumambulating: self.is_circumambulating,
            incense_progress: self.zen_scene.incense_progress,
            is_reflection_open: self.is_reflection_open,
            pending_reflection: self.pending_reflection.clone(),
            recent_unlocked_achievement: self.recent_unlocked_achievement.clone(),
            achievements: self.achievement_system.catalog_snapshot(),
            profile: self.profile.clone(),
            is_practice_records_open: self.is_practice_records_open,
            practice_records: self.practice_records.clone(),
            practice_stats: self.practice_stats.clone(),
            is_membership_open: self.is_membership_open,
            membership_plans: membership_plans(),
            is_edit_profile_open: self.is_edit_profile_open,
            toast_message: self.toast_message.clone(),
            sutras: all_sutras().to_vec(),
            dharma_packages: all_dharma_packages().to_vec(),
            globe_rot_lon_deg: self.globe_scene.rotation_lon_deg,
        }
    }

    pub fn render_result(&self, effects: Vec<HttpActionEffect>) -> DispatchResult {
        DispatchResult {
            snapshot: self.snapshot(),
            draw_commands: self.render_scene(self.last_viewport_w, self.last_viewport_h),
            effects,
        }
    }
}

pub fn format_country_label(code: &str) -> String {
    format!("{} {}", country_name_zh(code), code)
}

pub fn format_duration_minutes_zh(minutes: u32) -> String {
    format_duration_zh(minutes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn authed_profile(is_vip: bool) -> UserProfileDto {
        UserProfileDto {
            authenticated: true,
            openid: "oid_test_001".to_string(),
            user_id: 42,
            username: "huiming".to_string(),
            display_name: "慧明".to_string(),
            is_vip,
            vip_plan: if is_vip { "yearly".to_string() } else { "free".to_string() },
            ..UserProfileDto::default()
        }
    }

    #[test]
    fn default_state_is_honestly_unauthenticated_with_zero_online_and_no_fake_guest() {
        let st = FabushiClientState::new(1_000_000.0);
        assert!(!st.authenticated);
        assert!(!st.profile.authenticated);
        assert_eq!(st.profile.user_id, 0);
        assert_eq!(st.profile.user_no, 0);
        assert!(st.profile.username.is_empty());
        assert_eq!(st.online_global_sending_count, 0);
        assert_eq!(st.online_zen_room_count, 0);
        assert!(!st.can_use_3d());
    }

    #[test]
    fn unlock_membership_never_optimistically_grants_vip_until_payment_verified() {
        let mut st = FabushiClientState::new(1_000_000.0);

        // Unauthenticated attempt fails closed.
        let r0 = st.dispatch(UiCommand::UnlockMembership {
            plan: "yearly".to_string(),
        });
        assert!(!r0.snapshot.profile.is_vip);
        assert!(r0.effects.is_empty());

        // Authenticated attempt emits CreatePaymentOrder without flipping is_vip!
        st.dispatch(UiCommand::AuthSessionUpdated {
            profile: authed_profile(false),
            openid: "oid_test_001".to_string(),
        });
        let r1 = st.dispatch(UiCommand::UnlockMembership {
            plan: "yearly".to_string(),
        });
        assert!(!r1.snapshot.profile.is_vip);
        assert!(!r1.snapshot.can_use_3d);
        assert!(r1.effects.iter().any(|e| matches!(
            e,
            HttpActionEffect::CreatePaymentOrder { sku_id, .. } if sku_id == "vip_yearly"
        )));

        // Only PaymentVerified from server activates VIP.
        let r2 = st.dispatch(UiCommand::PaymentVerified {
            order: PaymentOrderDto {
                order_id: "ord_mapp_1".to_string(),
                sku_id: "vip_yearly".to_string(),
                title: "年度会员".to_string(),
                amount_minor: 1500,
                currency: "XTR".to_string(),
                allowed_rails: vec!["stars".to_string()],
                rail: Some("stars".to_string()),
                status: "paid".to_string(),
                pay_token: None,
                expires_at_unix: 2_000_000,
                paid_at_unix: Some(1_000_500),
            },
            profile: authed_profile(true),
        });
        assert!(r2.snapshot.profile.is_vip);
        assert!(r2.snapshot.can_use_3d);

        let r3 = st.dispatch(UiCommand::SelectHomeRenderMode {
            mode: RenderMode::ThreeD,
        });
        assert_eq!(r3.snapshot.home_render_mode, RenderMode::ThreeD);
    }

    #[test]
    fn broadcast_uses_real_server_chunk_acks_and_never_fabricates_timer_bytes() {
        let mut st = FabushiClientState::new(10_000.0);
        st.dispatch(UiCommand::ActivateDharmaMode);
        st.dispatch(UiCommand::AttachCustomFile {
            name: "video.mp4".into(),
            size_bytes: 47 * 1024 * 1024,
            preview_text: None,
        });

        // Direct global HTTPS (no-cors) / offline UDP send works even before cloud login,
        // emitting StartRealBroadcast without fabricating any transfer progress.
        let req = st.dispatch(UiCommand::SubmitComposer);
        assert!(req.snapshot.is_preparing_send);
        assert!(!req.snapshot.is_transferring);
        assert!(req.effects.iter().any(|e| matches!(
            e,
            HttpActionEffect::StartRealBroadcast {
                size_bytes,
                ..
            } if *size_bytes == 47 * 1024 * 1024
        )));

        // Ticking 10 seconds with NO real delivery ACKs must NOT fabricate any bytes or countries!
        for step in 1..=6 {
            let t = st.tick(1700.0, 10_000.0 + (step as f64) * 1700.0, 420.0, 780.0);
            assert_eq!(t.snapshot.verified_bytes_sent, 0);
            assert_eq!(t.snapshot.global_sent_count, 0);
        }

        // Authenticate for optional cloud leaderboard sync, then start real session & ack per-country deliveries.
        st.dispatch(UiCommand::AuthSessionUpdated {
            profile: authed_profile(false),
            openid: "oid_test_001".to_string(),
        });
        let started = st.dispatch(UiCommand::TransferSessionStarted {
            session_id: "bs_1".into(),
            content_title: "video.mp4".into(),
            content_kind: "本机文件".into(),
            target_countries: vec!["ALL".into()],
            total_bytes: 1_048_576,
            chunk_size_bytes: 524_288,
            total_chunks: 2,
        });
        assert!(started.snapshot.is_transferring);
        assert_eq!(started.snapshot.verified_bytes_sent, 0);

        let ack0 = st.dispatch(UiCommand::TransferChunkAcked {
            session_id: "bs_1".into(),
            chunk_index: 0,
            chunk_bytes: 524_288,
            received_bytes: 524_288,
            total_bytes: 1_048_576,
            throughput_bps: 4_000_000,
            country_code: Some("JP".into()),
            beam_duration_ms: Some(900.0),
        });
        assert_eq!(ack0.snapshot.verified_bytes_sent, 524_288);
        assert!((ack0.snapshot.current_country_progress - 0.5).abs() < 1e-6);
        assert_eq!(ack0.snapshot.current_sending_country, "日本");
        assert_eq!(ack0.snapshot.global_sent_count, 1);

        let done = st.dispatch(UiCommand::TransferCompleted {
            session_id: "bs_1".into(),
            verified_bytes: 1_048_576,
            sha256: "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789".into(),
            delivered_nodes: vec!["CN".into(), "JP".into()],
            total_transfer_bytes: 1_048_576,
            total_transfer_count: 1,
            leaderboard: None,
        });
        assert!(!done.snapshot.is_transferring);
        assert_eq!(done.snapshot.verified_bytes_sent, 1_048_576);
        assert_eq!(done.snapshot.profile.total_transfer_bytes, 1_048_576);
        assert_eq!(done.snapshot.global_sent_count, 2);
        assert!(done.snapshot.toast_message.as_deref().unwrap_or("").contains("2 个国家/地区"));
    }

    #[test]
    fn zen_room_practice_lock_chant_undo_and_honest_cloud_vs_local_toast() {
        let mut st = FabushiClientState::new(50_000.0);
        st.dispatch(UiCommand::SelectTab {
            tab: AppTab::ZenRoom,
        });

        let r0 = st.dispatch(UiCommand::StartPracticeSession);
        assert!(!r0.snapshot.is_in_session);
        assert!(r0.snapshot.is_practice_selector_open);

        let r1 = st.dispatch(UiCommand::SelectAndLockPractice {
            title: "金刚经".into(),
        });
        assert_eq!(r1.snapshot.locked_practice.as_ref().unwrap().title, "金刚经");
        let r1_dup = st.dispatch(UiCommand::SelectAndLockPractice {
            title: "心经".into(),
        });
        assert_eq!(
            r1_dup.snapshot.locked_practice.as_ref().unwrap().title,
            "金刚经"
        );

        let idle_cmds = st.render_scene(420.0, 780.0);
        assert!(idle_cmds
            .iter()
            .any(|c| matches!(c, CanvasDrawCmd::DrawText { text, .. } if text == "金刚经")));

        st.dispatch(UiCommand::StartPracticeSession);
        st.dispatch(UiCommand::IncrementChant);
        st.dispatch(UiCommand::IncrementChant);
        let r_undo = st.dispatch(UiCommand::UndoChant);
        assert_eq!(r_undo.snapshot.chant_count, 1);

        st.tick(250.0, 50_250.0, 420.0, 780.0);
        let r_end = st.dispatch(UiCommand::EndPracticeSession);
        assert!(!r_end.snapshot.is_in_session);
        assert!(r_end.snapshot.is_reflection_open);

        let r_save = st.dispatch(UiCommand::SaveReflection {
            notes: "清净欢喜".into(),
        });
        assert!(!r_save.snapshot.is_reflection_open);
        assert!(r_save.effects.iter().any(|e| matches!(
            e,
            HttpActionEffect::SavePracticeSession { notes: Some(n), .. } if n == "清净欢喜"
        )));

        // Local-only save does NOT falsely claim cloud sync.
        let local_ack = st.apply_http_effect(HttpResponsePayload::PracticeSessionSaved {
            record: PracticeRecordDto {
                id: 1,
                sutra_name: "金刚经".into(),
                sutra_source: "auto".into(),
                duration_minutes: 1,
                chant_count: 1,
                record_date: "2026-12-08".into(),
                local_time: "09:15".into(),
                is_manual: false,
                notes: Some("清净欢喜".into()),
                start_time: None,
                end_time: None,
                created_at: "2026-12-08T01:15:00Z".into(),
            },
            practice_stats: PracticeStatsDto::default(),
            profile: UserProfileDto::default(),
            synced_to_cloud: false,
        });
        assert!(local_ack
            .snapshot
            .toast_message
            .as_deref()
            .unwrap_or("")
            .contains("本机"));
    }

    #[test]
    fn tick_logic_only_and_live_metrics_snapshot_are_compact() {
        let mut st = FabushiClientState::new(10_000.0);
        let rot_before = st.globe_scene.rotation_lon_deg;
        let effects = st.tick_logic_only(1700.0, 11_700.0, 420.0, 780.0, false);
        assert!(effects.is_empty());
        assert!((st.globe_scene.rotation_lon_deg - rot_before).abs() < 1e-9);

        let full_json = serde_json::to_string(&st.snapshot()).unwrap();
        let live_json = serde_json::to_string(&st.live_metrics_snapshot()).unwrap();
        assert!(
            live_json.len() * 30 < full_json.len(),
            "live_metrics_snapshot should be >30x smaller than full snapshot: live={}B vs full={}B",
            live_json.len(),
            full_json.len()
        );
    }

    #[test]
    fn local_prayer_wheel_and_field_energy_modes_work_standalone_and_stacked() {
        let mut st = FabushiClientState::new(30_000.0);
        st.dispatch(UiCommand::ActivateDharmaMode);
        st.dispatch(UiCommand::SelectDharmaSutra {
            title: "心经".into(),
        });

        // Both modes are directly toggleable without VIP lock and reflect in region_summary.
        st.dispatch(UiCommand::SetLocalLoopbackEnabled { enabled: true });
        st.dispatch(UiCommand::SetFieldEnergyMode { enabled: true });
        assert!(st.is_local_loopback_enabled);
        assert!(st.is_field_energy_mode);
        assert_eq!(st.region_summary(), "全球、本地转经轮、本地场能");

        // Local-only mode (global turned off) still emits StartRealBroadcast with empty targets.
        st.dispatch(UiCommand::ToggleRegionAll { selected: false });
        assert!(!st.is_global_send_enabled);
        assert!(st.country_list.is_empty());
        assert_eq!(st.region_summary(), "本地转经轮、本地场能");

        let sub = st.dispatch(UiCommand::SubmitComposer);
        assert!(sub.effects.iter().any(|e| matches!(
            e,
            HttpActionEffect::StartRealBroadcast { target_countries, .. } if target_countries.is_empty()
        )));

        // Start local-only session and apply real TransferLocalProgress ticks (zero timer fabrication).
        st.dispatch(UiCommand::TransferSessionStarted {
            session_id: "local_1".into(),
            content_title: "心经".into(),
            content_kind: "佛典经文".into(),
            target_countries: Vec::new(),
            total_bytes: 12_000,
            chunk_size_bytes: 1_000,
            total_chunks: 12,
        });
        assert_eq!(st.current_sending_country, "本地转经轮 · 本地场能");

        let lp = st.dispatch(UiCommand::TransferLocalProgress {
            session_id: "local_1".into(),
            loopback_rounds: 4,
            field_pulses: 2,
            bytes_delta: 6_000,
            throughput_bps: 120_000,
            label: Some("本地转经轮 · 127.0.0.1".into()),
        });
        assert_eq!(lp.snapshot.loopback_count, 4);
        assert_eq!(lp.snapshot.field_broadcast_count, 2);
        assert_eq!(lp.snapshot.verified_bytes_sent, 6_000);

        let done = st.dispatch(UiCommand::TransferCompleted {
            session_id: "local_1".into(),
            verified_bytes: 12_000,
            sha256: "b".repeat(64),
            delivered_nodes: vec!["LOCAL_LOOPBACK".into(), "LOCAL_FIELD".into()],
            total_transfer_bytes: 12_000,
            total_transfer_count: 1,
            leaderboard: None,
        });
        let toast = done.snapshot.toast_message.unwrap_or_default();
        assert!(toast.contains("转经轮 4 圈"), "toast was: {toast}");
        assert!(toast.contains("场能 2 次"), "toast was: {toast}");
        assert!(!toast.contains("个节点"), "toast must never say 个节点: {toast}");
    }

    #[test]
    fn apply_progress_command_updates_counters_and_rejects_non_progress() {
        let mut st = FabushiClientState::new(40_000.0);
        st.dispatch(UiCommand::TransferSessionStarted {
            session_id: "lite_1".into(),
            content_title: "金刚经".into(),
            content_kind: "佛典经文".into(),
            target_countries: vec!["ALL".into()],
            total_bytes: 1_000_000,
            chunk_size_bytes: 250_000,
            total_chunks: 4,
        });

        assert!(st.apply_progress_command(UiCommand::TransferChunkAcked {
            session_id: "lite_1".into(),
            chunk_index: 0,
            chunk_bytes: 250_000,
            received_bytes: 250_000,
            total_bytes: 1_000_000,
            throughput_bps: 1_500_000,
            country_code: Some("JP".into()),
            beam_duration_ms: Some(900.0),
        }));
        assert_eq!(st.global_data_sent_bytes, 250_000);
        assert_eq!(st.global_sent_count, 1);
        assert_eq!(st.current_sending_country, "日本");
        assert!((st.current_country_progress - 0.25).abs() < 1e-6);

        assert!(st.apply_progress_command(UiCommand::TransferLocalProgress {
            session_id: "lite_1".into(),
            loopback_rounds: 6,
            field_pulses: 3,
            bytes_delta: 50_000,
            throughput_bps: 1_600_000,
            label: None,
        }));
        assert_eq!(st.loopback_count, 6);
        assert_eq!(st.field_broadcast_count, 3);
        assert_eq!(st.global_data_sent_bytes, 300_000);

        // Non-progress commands must return false without mutating state.
        assert!(!st.apply_progress_command(UiCommand::ToggleLooping));
        assert!(!st.is_looping);

        // Starting a new session must reset per-session counters so round 2 never inherits stale counts.
        st.dispatch(UiCommand::TransferSessionStarted {
            session_id: "lite_2".into(),
            content_title: "金刚经".into(),
            content_kind: "佛典经文".into(),
            target_countries: vec!["ALL".into()],
            total_bytes: 1_000_000,
            chunk_size_bytes: 250_000,
            total_chunks: 4,
        });
        assert_eq!(st.global_data_sent_bytes, 0);
        assert_eq!(st.global_sent_count, 0);
        assert_eq!(st.loopback_count, 0);
        assert_eq!(st.field_broadcast_count, 0);
    }
}
