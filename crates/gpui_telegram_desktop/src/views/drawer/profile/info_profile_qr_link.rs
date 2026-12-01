//! Info Profile QR Link component
//! Upstream: `Telegram/SourceFiles/info/profile/info_profile_qr_link.cpp:L1-L154`
//! Upstream: `Telegram/SourceFiles/info/profile/info_profile_qr_link.h:L1-L40`
//! Subsystem: info | Feature ID: TCG-N22 | Disposition: gpui_ui_1to1

use gpui::*;

/// QR code dialog view displaying an encoded self-hosted public link with centered logo.
#[derive(Debug, Clone)]
pub struct InfoProfileQrLinkProfile {
    pub link_url: String,
    pub title: String,
    pub qr_pixel_size: usize,
}

impl InfoProfileQrLinkProfile {
    pub const DEFAULT_QR_SIZE: usize = 200;

    pub fn new(link_url: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            link_url: link_url.into(),
            title: title.into(),
            qr_pixel_size: Self::DEFAULT_QR_SIZE,
        }
    }

    /// Encodes `self.link_url` into a real Reed-Solomon QR matrix and returns `(width, dark_modules)`.
    pub fn build_qr_matrix(&self) -> Option<(usize, Vec<bool>)> {
        let code =
            qrcode::QrCode::with_error_correction_level(self.link_url.as_bytes(), qrcode::EcLevel::M)
                .ok()?;
        let width = code.width();
        let modules = code
            .into_colors()
            .into_iter()
            .map(|c| matches!(c, qrcode::Color::Dark))
            .collect();
        Some((width, modules))
    }
}

impl Default for InfoProfileQrLinkProfile {
    fn default() -> Self {
        Self::new("https://connect.ombhrum.com", "Fabushi")
    }
}

impl Render for InfoProfileQrLinkProfile {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let size = (self.qr_pixel_size.max(96)) as f32;
        let qr_box: AnyElement = if let Some((width, modules)) = self.build_qr_matrix() {
            let cell = ((size - 20.0) / (width.max(1) as f32)).max(2.0);
            let mut grid = div()
                .p(px(10.0))
                .bg(rgb(0xffffff))
                .rounded_lg()
                .flex()
                .flex_col();
            for y in 0..width {
                let mut row = div().flex().flex_row();
                for x in 0..width {
                    let dark = modules[y * width + x];
                    row = row.child(
                        div()
                            .w(px(cell))
                            .h(px(cell))
                            .bg(rgb(if dark { 0x111111 } else { 0xffffff })),
                    );
                }
                grid = grid.child(row);
            }
            grid.into_any_element()
        } else {
            div()
                .w(px(size))
                .h(px(size))
                .bg(rgb(0xffffff))
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(0x666666))
                .child(self.link_url.clone())
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .items_center()
            .p(px(16.0))
            .bg(rgb(0x18222d))
            .rounded_xl()
            .gap(px(12.0))
            .child(qr_box)
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xffffff))
                    .child(self.title.clone()),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(0x8ea4be))
                    .child(self.link_url.clone()),
            )
    }
}
