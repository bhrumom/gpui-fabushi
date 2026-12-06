//! Embedded `image 0.25` thumbnail proxy (`/img/{preset}/{did}/{cid}`) and pluggable `BlobProvider`.

use std::collections::HashMap;
use std::future::Future;
use std::io::Cursor;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, RwLock};

use image::ImageEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;

use atproto_core::cid::CidV1;
use atproto_core::syntax::Did;
use atproto_pds::PdsService;

use crate::error::{AppViewError, AppViewResult};

/// Maximum accepted image dimension (width or height) to guard against decompression bombs.
pub const MAX_SOURCE_IMAGE_DIM: u32 = 16_384;

/// Maximum upstream blob size accepted by [`HttpPdsBlobProvider`] (`20 MiB`) to prevent OOM DoS.
pub const MAX_UPSTREAM_BLOB_BYTES: usize = 20 * 1024 * 1024;

/// Boxed `Send` future returned by object-safe [`BlobProvider`] implementations.
pub type BoxBlobFuture<'a> =
    Pin<Box<dyn Future<Output = AppViewResult<Option<(String, Vec<u8>)>>> + Send + 'a>>;

/// Strict allowlist of Bluesky AppView image proxy presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImagePreset {
    Avatar,
    AvatarThumbnail,
    Banner,
    FeedThumbnail,
    FeedFullsize,
}

impl ImagePreset {
    /// Parses a preset path segment strictly against the allowlist.
    pub fn parse(raw: &str) -> AppViewResult<Self> {
        if raw.contains("..") || raw.contains('/') || raw.contains('\\') {
            return Err(AppViewError::InvalidRequest(format!(
                "invalid image preset '{raw}'"
            )));
        }
        match raw {
            "avatar" => Ok(Self::Avatar),
            "avatar_thumbnail" => Ok(Self::AvatarThumbnail),
            "banner" => Ok(Self::Banner),
            "feed_thumbnail" => Ok(Self::FeedThumbnail),
            "feed_fullsize" => Ok(Self::FeedFullsize),
            _ => Err(AppViewError::InvalidRequest(format!(
                "unsupported image preset '{raw}'"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Avatar => "avatar",
            Self::AvatarThumbnail => "avatar_thumbnail",
            Self::Banner => "banner",
            Self::FeedThumbnail => "feed_thumbnail",
            Self::FeedFullsize => "feed_fullsize",
        }
    }

    /// Returns the maximum `(width, height)` bounding box for this preset.
    pub fn max_bounds(&self) -> (u32, u32) {
        match self {
            Self::Avatar => (256, 256),
            Self::AvatarThumbnail => (128, 128),
            Self::Banner => (1500, 500),
            Self::FeedThumbnail => (1000, 1000),
            Self::FeedFullsize => (2000, 2000),
        }
    }
}

/// Builds a canonical AppView thumbnail proxy URL for a blob CID.
pub fn build_image_url(
    service_url: &str,
    preset: ImagePreset,
    did: &Did,
    cid: &CidV1,
) -> String {
    let base = service_url.trim_end_matches('/');
    format!("{base}/img/{}/{did}/{cid}", preset.as_str())
}

/// Validates path segments `(preset, did, cid)` strictly before blob lookup.
pub fn parse_image_route_params(
    preset: &str,
    did_raw: &str,
    cid_raw: &str,
) -> AppViewResult<(ImagePreset, Did, CidV1)> {
    let parsed_preset = ImagePreset::parse(preset)?;
    if did_raw.contains("..") || did_raw.contains('/') || did_raw.contains('\\') {
        return Err(AppViewError::InvalidRequest(format!(
            "invalid did path segment '{did_raw}'"
        )));
    }
    if cid_raw.contains("..") || cid_raw.contains('/') || cid_raw.contains('\\') {
        return Err(AppViewError::InvalidRequest(format!(
            "invalid cid path segment '{cid_raw}'"
        )));
    }
    let did = Did::parse(did_raw)
        .map_err(|_| AppViewError::InvalidRequest(format!("invalid DID '{did_raw}'")))?;
    let cid = CidV1::from_str(cid_raw)
        .map_err(|_| AppViewError::InvalidRequest(format!("invalid CID '{cid_raw}'")))?;
    Ok((parsed_preset, did, cid))
}

/// Pluggable async blob fetcher backing the `/img/{preset}/{did}/{cid}` thumbnail proxy.
pub trait BlobProvider: Send + Sync {
    fn fetch_blob<'a>(&'a self, did: &'a Did, cid: &'a CidV1) -> BoxBlobFuture<'a>;
}

/// In-process `BlobProvider` delegating directly to an attached `atproto_pds::PdsService`.
pub struct PdsBlobProvider {
    pds: PdsService,
}

impl PdsBlobProvider {
    pub fn new(pds: PdsService) -> Self {
        Self { pds }
    }
}

impl BlobProvider for PdsBlobProvider {
    fn fetch_blob<'a>(&'a self, did: &'a Did, cid: &'a CidV1) -> BoxBlobFuture<'a> {
        Box::pin(async move {
            match self.pds.sync_get_blob(did, cid) {
                Ok((mime, bytes)) => Ok(Some((mime, bytes))),
                Err(
                    atproto_pds::error::PdsError::BlobNotFound(_)
                    | atproto_pds::error::PdsError::RepoNotFound(_)
                    | atproto_pds::error::PdsError::RepoTakendown(_)
                    | atproto_pds::error::PdsError::RepoDeactivated(_)
                    | atproto_pds::error::PdsError::AccountTakedown(_)
                    | atproto_pds::error::PdsError::InvalidRequest(_),
                ) => Ok(None),
                Err(e) => Err(AppViewError::Internal(format!(
                    "pds sync_get_blob failed: {e}"
                ))),
            }
        })
    }
}

/// In-memory `BlobProvider` useful for standalone AppView setups and unit/integration tests.
#[derive(Clone, Default)]
pub struct MemoryBlobProvider {
    blobs: Arc<RwLock<HashMap<(Did, CidV1), (String, Vec<u8>)>>>,
}

impl MemoryBlobProvider {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, did: Did, cid: CidV1, mime_type: impl Into<String>, bytes: Vec<u8>) {
        self.blobs
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert((did, cid), (mime_type.into(), bytes));
    }
}

impl BlobProvider for MemoryBlobProvider {
    fn fetch_blob<'a>(&'a self, did: &'a Did, cid: &'a CidV1) -> BoxBlobFuture<'a> {
        Box::pin(async move {
            Ok(self
                .blobs
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(did.clone(), cid.clone()))
                .cloned())
        })
    }
}

/// HTTP `com.atproto.sync.getBlob` `BlobProvider` targeting an upstream PDS base URL.
pub struct HttpPdsBlobProvider {
    pds_base_url: String,
    http: reqwest::Client,
}

impl HttpPdsBlobProvider {
    pub fn new(pds_base_url: String, http: reqwest::Client) -> Self {
        Self {
            pds_base_url: pds_base_url.trim_end_matches('/').to_owned(),
            http,
        }
    }
}

impl BlobProvider for HttpPdsBlobProvider {
    fn fetch_blob<'a>(&'a self, did: &'a Did, cid: &'a CidV1) -> BoxBlobFuture<'a> {
        Box::pin(async move {
            let mut url = url::Url::parse(&format!(
                "{}/xrpc/com.atproto.sync.getBlob",
                self.pds_base_url
            ))
            .map_err(|e| AppViewError::Internal(format!("invalid pds_base_url: {e}")))?;
            url.query_pairs_mut()
                .append_pair("did", did.as_str())
                .append_pair("cid", &cid.to_string());
            let mut resp = self
                .http
                .get(url)
                .send()
                .await
                .map_err(|e| AppViewError::Internal(format!("upstream getBlob failed: {e}")))?;
            if resp.status().as_u16() == 404 || resp.status().as_u16() == 400 {
                return Ok(None);
            }
            if !resp.status().is_success() {
                return Err(AppViewError::Internal(format!(
                    "upstream getBlob returned HTTP {}",
                    resp.status()
                )));
            }
            if let Some(cl) = resp.content_length()
                && cl > MAX_UPSTREAM_BLOB_BYTES as u64
            {
                return Err(AppViewError::InvalidRequest(format!(
                    "upstream blob exceeds maximum allowed size of {MAX_UPSTREAM_BLOB_BYTES} bytes"
                )));
            }
            let mime = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_owned();
            let mut bytes = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| {
                AppViewError::Internal(format!("reading upstream blob failed: {e}"))
            })? {
                if bytes.len().saturating_add(chunk.len()) > MAX_UPSTREAM_BLOB_BYTES {
                    return Err(AppViewError::InvalidRequest(format!(
                        "upstream blob exceeds maximum allowed size of {MAX_UPSTREAM_BLOB_BYTES} bytes"
                    )));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(Some((mime, bytes)))
        })
    }
}

/// Computes downscale-only aspect-preserving dimensions `(target_w, target_h)` without FP drift.
pub fn fit_dimensions_downscale_only(
    orig_w: u32,
    orig_h: u32,
    max_w: u32,
    max_h: u32,
) -> (u32, u32) {
    if orig_w <= max_w && orig_h <= max_h {
        return (orig_w.max(1), orig_h.max(1));
    }
    let lhs = u64::from(orig_w) * u64::from(max_h);
    let rhs = u64::from(orig_h) * u64::from(max_w);
    if lhs > rhs {
        let target_w = max_w.max(1);
        let target_h = ((u64::from(orig_h) * u64::from(target_w)) / u64::from(orig_w).max(1)) as u32;
        (target_w, target_h.max(1))
    } else {
        let target_h = max_h.max(1);
        let target_w = ((u64::from(orig_w) * u64::from(target_h)) / u64::from(orig_h).max(1)) as u32;
        (target_w.max(1), target_h)
    }
}

/// Decodes raw image bytes (`png`, `jpeg`, `webp`), enforces source bounds, downscales
/// aspect-preserving to `preset.max_bounds()`, converts to RGB8 before JPEG encoding so
/// RGBA8 inputs (e.g. transparent 1x1 PNGs) never fail, and returns `("image/jpeg", bytes)`.
pub fn process_image_preset(
    raw_bytes: &[u8],
    preset: ImagePreset,
) -> AppViewResult<(String, Vec<u8>)> {
    if raw_bytes.is_empty() {
        return Err(AppViewError::InvalidRequest("empty image payload".to_owned()));
    }
    let decoded = match image::guess_format(raw_bytes) {
        Ok(fmt) => image::load_from_memory_with_format(raw_bytes, fmt),
        Err(_) => image::load_from_memory(raw_bytes),
    }
    .map_err(|e| AppViewError::InvalidRequest(format!("failed to decode image: {e}")))?;

    let (orig_w, orig_h) = (decoded.width(), decoded.height());
    if orig_w == 0
        || orig_h == 0
        || orig_w > MAX_SOURCE_IMAGE_DIM
        || orig_h > MAX_SOURCE_IMAGE_DIM
    {
        return Err(AppViewError::InvalidRequest(format!(
            "image dimensions {orig_w}x{orig_h} out of allowed bounds 1..={MAX_SOURCE_IMAGE_DIM}"
        )));
    }

    let (max_w, max_h) = preset.max_bounds();
    let (target_w, target_h) = fit_dimensions_downscale_only(orig_w, orig_h, max_w, max_h);
    let resized = if target_w != orig_w || target_h != orig_h {
        decoded.resize_exact(target_w, target_h, FilterType::Lanczos3)
    } else {
        decoded
    };

    // Convert RGBA8/LumaA/etc. -> RGB8 before JPEG encoding so transparent PNGs never error.
    let rgb = resized.to_rgb8();
    let mut out = Vec::new();
    let encoder = JpegEncoder::new_with_quality(Cursor::new(&mut out), 85);
    encoder
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| AppViewError::Internal(format!("jpeg encoding failed: {e}")))?;

    Ok(("image/jpeg".to_owned(), out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::png::PngEncoder;

    #[test]
    fn process_rgba8_png_and_resize_bounds() {
        // 1x1 transparent RGBA8 PNG
        let mut png_1x1 = Vec::new();
        PngEncoder::new(&mut png_1x1)
            .write_image(&[0u8, 0, 0, 0], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let (mime, out) = process_image_preset(&png_1x1, ImagePreset::Avatar).unwrap();
        assert_eq!(mime, "image/jpeg");
        let img = image::load_from_memory(&out).unwrap();
        assert_eq!((img.width(), img.height()), (1, 1));

        // 400x200 RGBA8 PNG resized to avatar_thumbnail (max 128x128 -> 128x64)
        let raw_rgba = vec![120u8; 400 * 200 * 4];
        let mut png_large = Vec::new();
        PngEncoder::new(&mut png_large)
            .write_image(&raw_rgba, 400, 200, image::ExtendedColorType::Rgba8)
            .unwrap();
        let (_, out_thumb) =
            process_image_preset(&png_large, ImagePreset::AvatarThumbnail).unwrap();
        let thumb = image::load_from_memory(&out_thumb).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (128, 64));

        // Invalid preset & traversal rejected
        assert!(ImagePreset::parse("../etc/passwd").is_err());
        assert!(ImagePreset::parse("invalid_preset").is_err());
    }
}
