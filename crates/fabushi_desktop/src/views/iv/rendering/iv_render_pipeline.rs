//! Multi-stage render pipeline for Instant View

use super::iv_layout_cache::IvLayoutCache;
use super::iv_paint_context::IvPaintContext;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PipelineStage {
    #[default]
    Idle,
    LayoutPass,
    RasterizePass,
    CompositePass,
}

#[derive(Debug, Clone, Default)]
pub struct IvRenderPipeline {
    pub current_stage: PipelineStage,
    pub layout_cache: IvLayoutCache,
    pub paint_context: IvPaintContext,
}

impl IvRenderPipeline {
    pub fn new() -> Self {
        Self::default()
    }


}
