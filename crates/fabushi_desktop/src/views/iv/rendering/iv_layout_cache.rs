//! Layout cache for Instant View

use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub struct BlockGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Default)]
pub struct IvLayoutCache {
    pub cached_geometries: HashMap<usize, BlockGeometry>,
    pub total_document_height: f32,
    pub is_valid: bool,
}

impl IvLayoutCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&mut self) {
        self.cached_geometries.clear();
        self.total_document_height = 0.0;
        self.is_valid = false;
    }


}
