//! Pattern tables and lexical constants for [`super::moments_quality`].

pub(crate) const CLICHE_HEADLINE_PATTERNS_ZH: &[&str] = &[
    "不等于", "不等同于", "不是一回事", "是两回事", "也可能是错的", "可能是错的",
    "不一定对", "别只看", "不能只看", "不要只看", "日常总结", "今日小结",
    "今日总结", "排查小记", "工作日报", "任务日报", "试着改写", "沟通技巧",
    "沟通小贴士", "效率小贴士", "日常小贴士", "顺手记录", "小经验",
];

pub(crate) const CLICHE_HEADLINE_PATTERNS_EN: &[&str] = &[
    "does not equal", "doesn't equal", "does not mean", "doesn't mean",
    "is not the same as", "might still be wrong", "could still be wrong",
    "don't just check", "do not just check", "remember to check",
    "daily summary", "quick tip", "pro tip:", "try rewriting",
    "communication tip", "phrasing tip",
];

pub(crate) const LOW_NUTRITION_BODY_PATTERNS_ZH: &[&str] = &[
    "是两回事", "不是一回事", "不能只看开关", "还要核对任务状态",
    "本次完成了0轮", "本次完成了 0 轮", "可以在小程序里重新载入",
    "启动后看实时进度是否增长", "发送计数也不等同于", "这两件事要分开验证",
    "遇到只暂存的情况", "养成好习惯", "试着改写", "改写一下",
    "下次发消息", "日常小贴士", "效率小贴士", "沟通小贴士",
    "高情商", "话术", "这样问更好", "这样说更好",
];

pub(crate) const LOW_NUTRITION_BODY_PATTERNS_EN: &[&str] = &[
    "two different things", "don't just look at the switch",
    "completed 0 rounds", "verify these two things separately",
    "always double check everything", "good habit to keep",
    "try rewriting", "rephrase your message", "when texting",
    "say this instead",
];

pub(crate) const SHALLOW_STATUS_CHECK_OPENINGS_ZH: &[&str] = &[
    "我在核对", "我核对", "今天核对", "刚刚核对", "刚才核对",
    "检查状态时发现", "查看状态时发现",
];

pub(crate) const CAUSAL_SIGNALS_ZH: &[&str] = &[
    "根因", "原因", "机制", "原理", "本质", "因为", "由于", "导致",
    "触发", "回退", "兜底", "重写", "拦截", "冲突", "死锁", "竞态",
    "超时", "缓存", "生命周期", "状态机", "协议", "内核", "并发",
    "边界", "默认行为", "重定向", "解析", "权衡", "瓶颈", "缺陷",
];

pub(crate) const CAUSAL_SIGNALS_EN: &[&str] = &[
    "root cause", "because", "caused by", "due to", "mechanism",
    "under the hood", "fallback", "rewrite", "deadlock", "contention",
    "race condition", "timeout", "mismatch", "default behavior",
    "protocol", "lifecycle", "cache", "routing", "bottleneck",
    "trade-off", "tradeoff", "leads to", "triggers",
];

pub(crate) const RESOLUTION_SIGNALS_ZH: &[&str] = &[
    "解决", "修复", "改为", "改成", "替换", "配置", "设置", "隔离",
    "拆成", "方案", "步骤", "验证", "实测", "压测", "基准", "对比",
    "规避", "防范", "防线", "检查清单", "做法", "策略", "改造",
    "迁移", "落地", "显式", "强制校验",
];

pub(crate) const RESOLUTION_SIGNALS_EN: &[&str] = &[
    "fix", "fixed", "resolved", "solution", "configured", "config",
    "replace", "switched to", "switch to", "isolate", "verified",
    "benchmark", "measured", "checklist", "workaround", "mitigation",
    "pattern", "strategy", "instead of", "prevent", "enforce", "verify",
];

pub(crate) const GENERIC_JUNK_TAGS: &[&str] = &[
    "任务状态", "发送状态", "排查经验", "日常总结", "经验分享",
    "工作总结", "今日总结", "心得", "记录", "笔记", "小贴士",
    "状态", "总结", "经验", "分享", "日常",
    "status", "summary", "tips", "misc", "general", "notes",
    "experience", "insight", "update", "daily",
];
