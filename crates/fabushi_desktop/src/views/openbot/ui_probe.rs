//! Deterministic headless `ui-probe` evaluator delegating directly to `fabushi_ui_specs::ui_probe`.

pub use fabushi_ui_specs::ui_probe::{
    ALL_UI_PROBE_SCENARIOS, LiveFusionSnapshot, UiProbeError, evaluate_ui_probe,
};
