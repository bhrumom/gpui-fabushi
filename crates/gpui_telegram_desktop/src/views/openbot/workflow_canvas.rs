//! Minimal compatibility stub for unified Fabushi workflow state.

use gpui::{Div, Styled, div, px};

use crate::theme::openbot_palette::OpenBotPalette;

#[derive(Debug, Clone, Default)]
pub struct WorkflowCanvasState {
    pub workflow_id: String,
    pub title: String,
    pub window_topbar_hosted: bool,
    pub hydrated_from_store: bool,
    pub selected_workflow_id: Option<String>,
}

impl WorkflowCanvasState {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    pub fn load_graph_json(&mut self, _val: &serde_json::Value) -> Result<(), String> {
        Ok(())
    }
}

pub fn render_workflow_window_topbar<V: 'static>(
    _state: &WorkflowCanvasState,
    _palette: &OpenBotPalette,
    _lang_id: &str,
    _cx: &mut gpui::Context<V>,
) -> Div {
    div().h(px(36.0)).w_full()
}
