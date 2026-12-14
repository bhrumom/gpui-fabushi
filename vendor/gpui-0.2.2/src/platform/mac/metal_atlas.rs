use crate::{
    AtlasKey, AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds, DevicePixels, PlatformAtlas,
    Point, Size, platform::AtlasTextureList,
};
use anyhow::{Context as _, Result};
use collections::FxHashMap;
use derive_more::{Deref, DerefMut};
use etagere::BucketedAtlasAllocator;
use metal::Device;
use parking_lot::Mutex;
use std::borrow::Cow;

pub(crate) struct MetalAtlas(Mutex<MetalAtlasState>);

impl MetalAtlas {
    pub(crate) fn new(device: Device) -> Self {
        MetalAtlas(Mutex::new(MetalAtlasState {
            device: AssertSend(device),
            monochrome_textures: Default::default(),
            polychrome_textures: Default::default(),
            tiles_by_key: Default::default(),
        }))
    }

    #[allow(dead_code)]
    pub(crate) fn metal_texture(&self, id: AtlasTextureId) -> metal::Texture {
        self.0.lock().texture(id).metal_texture.clone()
    }

    pub(crate) fn try_metal_texture(&self, id: AtlasTextureId) -> Option<metal::Texture> {
        self.0
            .lock()
            .try_texture(id)
            .map(|texture| texture.metal_texture.clone())
    }
}

struct MetalAtlasState {
    device: AssertSend<Device>,
    monochrome_textures: AtlasTextureList<MetalAtlasTexture>,
    polychrome_textures: AtlasTextureList<MetalAtlasTexture>,
    tiles_by_key: FxHashMap<AtlasKey, AtlasTile>,
}

impl PlatformAtlas for MetalAtlas {
    fn get_or_insert_with<'a>(
        &self,
        key: &AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        let mut lock = self.0.lock();
        if let Some(tile) = lock.tiles_by_key.get(key) {
            Ok(Some(tile.clone()))
        } else {
            let Some((size, bytes)) = build()? else {
                return Ok(None);
            };
            let tile = lock
                .allocate(size, key.texture_kind())
                .context("failed to allocate")?;
            let texture = lock.texture(tile.texture_id);
            texture.upload(tile.bounds, &bytes);
            lock.tiles_by_key.insert(key.clone(), tile.clone());
            Ok(Some(tile))
        }
    }

    fn remove(&self, key: &AtlasKey) {
        let mut lock = self.0.lock();
        let Some(tile) = lock.tiles_by_key.remove(key) else {
            return;
        };
        let id = tile.texture_id;

        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &mut lock.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut lock.polychrome_textures,
        };

        let Some(texture_slot) = textures
            .textures
            .get_mut(id.index as usize)
            .filter(|texture| texture.as_ref().is_some_and(|v| v.id == id))
        else {
            return;
        };

        if let Some(mut texture) = texture_slot.take() {
            texture.allocator.deallocate(tile.tile_id.into());
            texture.decrement_ref_count();

            if texture.is_unreferenced() {
                textures.free_list.push(id.index as usize);
            } else {
                *texture_slot = Some(texture);
            }
        }
    }
}

impl MetalAtlasState {
    fn allocate(
        &mut self,
        size: Size<DevicePixels>,
        texture_kind: AtlasTextureKind,
    ) -> Option<AtlasTile> {
        {
            let textures = match texture_kind {
                AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
                AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            };

            if let Some(tile) = textures
                .iter_mut()
                .rev()
                .find_map(|texture| texture.allocate(size))
            {
                return Some(tile);
            }
        }

        let texture = self.push_texture(size, texture_kind);
        texture.allocate(size)
    }

    fn push_texture(
        &mut self,
        min_size: Size<DevicePixels>,
        kind: AtlasTextureKind,
    ) -> &mut MetalAtlasTexture {
        const DEFAULT_ATLAS_SIZE: Size<DevicePixels> = Size {
            width: DevicePixels(1024),
            height: DevicePixels(1024),
        };
        // Max texture size on all modern Apple GPUs. Anything bigger than that crashes in validateWithDevice.
        const MAX_ATLAS_SIZE: Size<DevicePixels> = Size {
            width: DevicePixels(16384),
            height: DevicePixels(16384),
        };
        let size = min_size.min(&MAX_ATLAS_SIZE).max(&DEFAULT_ATLAS_SIZE);
        let texture_descriptor = metal::TextureDescriptor::new();
        texture_descriptor.set_width(size.width.into());
        texture_descriptor.set_height(size.height.into());
        let pixel_format;
        let usage;
        match kind {
            AtlasTextureKind::Monochrome => {
                pixel_format = metal::MTLPixelFormat::A8Unorm;
                usage = metal::MTLTextureUsage::ShaderRead;
            }
            AtlasTextureKind::Polychrome => {
                pixel_format = metal::MTLPixelFormat::BGRA8Unorm;
                usage = metal::MTLTextureUsage::ShaderRead;
            }
        }
        texture_descriptor.set_pixel_format(pixel_format);
        texture_descriptor.set_usage(usage);
        let metal_texture = self.device.new_texture(&texture_descriptor);

        let texture_list = match kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
        };

        let index = texture_list.free_list.pop();

        let atlas_texture = MetalAtlasTexture {
            id: AtlasTextureId {
                index: index.unwrap_or(texture_list.textures.len()) as u32,
                kind,
            },
            allocator: etagere::BucketedAtlasAllocator::new(size.into()),
            metal_texture: AssertSend(metal_texture),
            live_atlas_keys: 0,
        };

        if let Some(ix) = index {
            texture_list.textures[ix] = Some(atlas_texture);
            texture_list.textures.get_mut(ix)
        } else {
            texture_list.textures.push(Some(atlas_texture));
            texture_list.textures.last_mut()
        }
        .unwrap()
        .as_mut()
        .unwrap()
    }

    fn texture(&self, id: AtlasTextureId) -> &MetalAtlasTexture {
        self.try_texture(id).unwrap()
    }

    fn try_texture(&self, id: AtlasTextureId) -> Option<&MetalAtlasTexture> {
        let textures = match id.kind {
            crate::AtlasTextureKind::Monochrome => &self.monochrome_textures,
            crate::AtlasTextureKind::Polychrome => &self.polychrome_textures,
        };
        textures.textures.get(id.index as usize)?.as_ref()
    }
}

struct MetalAtlasTexture {
    id: AtlasTextureId,
    allocator: BucketedAtlasAllocator,
    metal_texture: AssertSend<metal::Texture>,
    live_atlas_keys: u32,
}

impl MetalAtlasTexture {
    fn allocate(&mut self, size: Size<DevicePixels>) -> Option<AtlasTile> {
        let allocation = self.allocator.allocate(size.into())?;
        let tile = AtlasTile {
            texture_id: self.id,
            tile_id: allocation.id.into(),
            bounds: Bounds {
                origin: allocation.rectangle.min.into(),
                size,
            },
            padding: 0,
        };
        self.live_atlas_keys += 1;
        Some(tile)
    }

    fn upload(&self, bounds: Bounds<DevicePixels>, bytes: &[u8]) {
        let region = metal::MTLRegion::new_2d(
            bounds.origin.x.into(),
            bounds.origin.y.into(),
            bounds.size.width.into(),
            bounds.size.height.into(),
        );
        self.metal_texture.replace_region(
            region,
            0,
            bytes.as_ptr() as *const _,
            bounds.size.width.to_bytes(self.bytes_per_pixel()) as u64,
        );
    }

    fn bytes_per_pixel(&self) -> u8 {
        use metal::MTLPixelFormat::*;
        match self.metal_texture.pixel_format() {
            A8Unorm | R8Unorm => 1,
            RGBA8Unorm | BGRA8Unorm => 4,
            _ => unimplemented!(),
        }
    }

    fn decrement_ref_count(&mut self) {
        self.live_atlas_keys = self.live_atlas_keys.saturating_sub(1);
    }

    fn is_unreferenced(&mut self) -> bool {
        self.live_atlas_keys == 0
    }
}

impl From<Size<DevicePixels>> for etagere::Size {
    fn from(size: Size<DevicePixels>) -> Self {
        etagere::Size::new(size.width.into(), size.height.into())
    }
}

impl From<etagere::Point> for Point<DevicePixels> {
    fn from(value: etagere::Point) -> Self {
        Point {
            x: DevicePixels::from(value.x),
            y: DevicePixels::from(value.y),
        }
    }
}

impl From<etagere::Size> for Size<DevicePixels> {
    fn from(size: etagere::Size) -> Self {
        Size {
            width: DevicePixels::from(size.width),
            height: DevicePixels::from(size.height),
        }
    }
}

impl From<etagere::Rectangle> for Bounds<DevicePixels> {
    fn from(rectangle: etagere::Rectangle) -> Self {
        Bounds {
            origin: rectangle.min.into(),
            size: rectangle.size().into(),
        }
    }
}

#[derive(Deref, DerefMut)]
struct AssertSend<T>(T);

unsafe impl<T> Send for AssertSend<T> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImageId, RenderImageParams};

    fn test_image_key(id: usize) -> AtlasKey {
        AtlasKey::Image(RenderImageParams {
            image_id: ImageId(id),
            frame_index: 0,
        })
    }

    #[test]
    fn remove_is_idempotent_and_preserves_sibling_textures() {
        let Some(device) = metal::Device::system_default() else {
            return;
        };
        let atlas = MetalAtlas::new(device);
        let tile_size = Size {
            width: DevicePixels(32),
            height: DevicePixels(32),
        };
        let pixels = vec![0u8; 32 * 32 * 4];

        let key_a = test_image_key(1);
        let key_b = test_image_key(2);

        let tile_a = atlas
            .get_or_insert_with(&key_a, &mut || {
                Ok(Some((tile_size, Cow::Borrowed(&pixels))))
            })
            .unwrap()
            .unwrap();
        let tile_b = atlas
            .get_or_insert_with(&key_b, &mut || {
                Ok(Some((tile_size, Cow::Borrowed(&pixels))))
            })
            .unwrap()
            .unwrap();
        assert_eq!(tile_a.texture_id, tile_b.texture_id);

        // Removing key_a twice must be a no-op on the second call and must NOT
        // decrement the shared texture's refcount down to zero while key_b is live.
        atlas.remove(&key_a);
        atlas.remove(&key_a);

        assert!(
            atlas.try_metal_texture(tile_b.texture_id).is_some(),
            "shared texture must remain alive for sibling key_b after repeated remove(key_a)"
        );

        // Removing key_b now frees the texture cleanly.
        atlas.remove(&key_b);
        assert!(
            atlas.try_metal_texture(tile_b.texture_id).is_none(),
            "texture slot should be freed once all keys are removed"
        );

        // Re-inserting key_a after its former texture was freed must allocate a valid
        // texture rather than returning a dangling tile pointing to None.
        let tile_a_reborn = atlas
            .get_or_insert_with(&key_a, &mut || {
                Ok(Some((tile_size, Cow::Borrowed(&pixels))))
            })
            .unwrap()
            .unwrap();
        assert!(
            atlas.try_metal_texture(tile_a_reborn.texture_id).is_some(),
            "re-inserted key_a must point to a live texture"
        );
    }

    #[test]
    fn try_metal_texture_returns_none_for_out_of_bounds_id() {
        let Some(device) = metal::Device::system_default() else {
            return;
        };
        let atlas = MetalAtlas::new(device);
        let invalid = AtlasTextureId {
            index: 999,
            kind: AtlasTextureKind::Polychrome,
        };
        assert!(atlas.try_metal_texture(invalid).is_none());
    }

    #[test]
    fn remove_reclaims_tile_space_in_shared_texture() {
        let Some(device) = metal::Device::system_default() else {
            return;
        };
        let atlas = MetalAtlas::new(device);
        let pin_size = Size {
            width: DevicePixels(32),
            height: DevicePixels(32),
        };
        let big_size = Size {
            width: DevicePixels(768),
            height: DevicePixels(480),
        };
        let pin_pixels = vec![0u8; 32 * 32 * 4];
        let big_pixels = vec![0u8; 768 * 480 * 4];

        // Pin a small sibling tile in texture 0 so the backing texture never hits refcount 0.
        let pin_key = test_image_key(100);
        let pin_tile = atlas
            .get_or_insert_with(&pin_key, &mut || {
                Ok(Some((pin_size, Cow::Borrowed(&pin_pixels))))
            })
            .unwrap()
            .unwrap();

        let first_big_key = test_image_key(101);
        let first_big = atlas
            .get_or_insert_with(&first_big_key, &mut || {
                Ok(Some((big_size, Cow::Borrowed(&big_pixels))))
            })
            .unwrap()
            .unwrap();
        assert_eq!(first_big.texture_id, pin_tile.texture_id);

        // Repeatedly removing and re-inserting large tiles must reuse the same texture instead
        // of allocating unbounded new 1024x1024 Metal textures.
        atlas.remove(&first_big_key);
        for id in 102..112 {
            let key = test_image_key(id);
            let tile = atlas
                .get_or_insert_with(&key, &mut || {
                    Ok(Some((big_size, Cow::Borrowed(&big_pixels))))
                })
                .unwrap()
                .unwrap();
            assert_eq!(
                tile.texture_id, pin_tile.texture_id,
                "deallocated tile rect must be reused in texture 0 on iteration {id}"
            );
            atlas.remove(&key);
        }

        atlas.remove(&pin_key);
    }
}
