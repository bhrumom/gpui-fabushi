//! Font and typography manager for Instant View

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IvFontFamily {
    #[default]
    System,
    Serif,
    SansSerif,
    Monospace,
}

#[derive(Debug, Clone)]
pub struct IvFontManager {
    pub current_family: IvFontFamily,
    pub base_size: f32,
    pub line_height: f32,
}

impl Default for IvFontManager {
    fn default() -> Self {
        Self {
            current_family: IvFontFamily::System,
            base_size: 16.0,
            line_height: 1.6,
        }
    }
}

impl IvFontManager {
    pub fn new() -> Self {
        Self::default()
    }


}
