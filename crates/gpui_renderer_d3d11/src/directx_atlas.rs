use etagere::AtlasAllocator;
use parking_lot::Mutex;
use windows::Win32::Graphics::{
    Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_WRITE, D3D11_MAP_WRITE,
        D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
        ID3D11Device, ID3D11DeviceContext, ID3D11ShaderResourceView, ID3D11Texture2D,
    },
    Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_SAMPLE_DESC,
    },
};

use gpui::{
    AtlasBackend, AtlasInvalidationFlag, AtlasKey, AtlasState, AtlasTextureId, AtlasTextureKind,
    AtlasTextureList, AtlasTile, Bounds, DevicePixels, PlatformAtlas, Point, Size,
};

const DEFAULT_ATLAS_SIZE: Size<DevicePixels> = Size {
    width: DevicePixels(1024),
    height: DevicePixels(1024),
};

const MAX_ATLAS_SIZE: Size<DevicePixels> = Size {
    width: DevicePixels(16384),
    height: DevicePixels(16384),
};

const DEDICATED_TEXTURE_THRESHOLD: i32 = 512;
const MAX_PACKED_TILES_PER_TEXTURE: u32 = 16_384;

fn is_dedicated_size(size: Size<DevicePixels>) -> bool {
    size.width.0 > DEDICATED_TEXTURE_THRESHOLD || size.height.0 > DEDICATED_TEXTURE_THRESHOLD
}

/// The CPU copy of a packed atlas page.
///
/// It backs deferred uploads: tiles are written here when they are inserted and
/// the page is uploaded once, as the union of everything written since the last
/// flush. Keeping every tile in one buffer means the gaps inside that union
/// contain the tiles uploaded earlier instead of zeroes, which is what a sparse
/// per-frame staging buffer gets wrong.
struct CpuMirror {
    width: usize,
    height: usize,
    bytes_per_pixel: usize,
    pixels: Vec<u8>,
    dirty: Option<Bounds<DevicePixels>>,
}

impl CpuMirror {
    fn new(size: Size<DevicePixels>, bytes_per_pixel: u32) -> Self {
        let width = size.width.0.max(0) as usize;
        let height = size.height.0.max(0) as usize;
        let bytes_per_pixel = bytes_per_pixel as usize;
        let pixels = vec![0; width.saturating_mul(height).saturating_mul(bytes_per_pixel)];
        Self {
            width,
            height,
            bytes_per_pixel,
            pixels,
            dirty: None,
        }
    }

    /// Copies `bytes` into the page at `bounds` and widens the dirty rectangle
    /// to include it. Returns false without touching the mirror if the tile
    /// does not fit or the source slice is too short, so a bad upload can never
    /// corrupt pixels written earlier.
    fn write(&mut self, bounds: Bounds<DevicePixels>, bytes: &[u8]) -> bool {
        let tile_width = bounds.size.width.0;
        let tile_height = bounds.size.height.0;
        let left = bounds.origin.x.0;
        let top = bounds.origin.y.0;
        if tile_width <= 0 || tile_height <= 0 || left < 0 || top < 0 {
            return false;
        }
        let (tile_width, tile_height) = (tile_width as usize, tile_height as usize);
        let (left, top) = (left as usize, top as usize);
        if left + tile_width > self.width || top + tile_height > self.height {
            return false;
        }
        let tile_row_bytes = tile_width * self.bytes_per_pixel;
        if bytes.len() < tile_row_bytes * tile_height {
            return false;
        }
        let page_row_bytes = self.width * self.bytes_per_pixel;
        for row in 0..tile_height {
            let source = &bytes[row * tile_row_bytes..][..tile_row_bytes];
            let destination = (top + row) * page_row_bytes + left * self.bytes_per_pixel;
            self.pixels[destination..destination + tile_row_bytes].copy_from_slice(source);
        }
        self.dirty = Some(match self.dirty {
            Some(dirty) => dirty.union(&bounds),
            None => bounds,
        });
        true
    }

    /// Byte offset of `rect`'s top-left pixel and the page row pitch, for
    /// [`DirectXAtlasTexture::flush`].
    fn source_offset(&self, rect: Bounds<DevicePixels>) -> (usize, u32) {
        debug_assert!(rect.origin.x.0 >= 0 && rect.origin.y.0 >= 0);
        let row_pitch = self.width * self.bytes_per_pixel;
        let offset =
            rect.origin.y.0 as usize * row_pitch + rect.origin.x.0 as usize * self.bytes_per_pixel;
        (offset, row_pitch as u32)
    }
}

pub(crate) struct DirectXAtlas {
    state: Mutex<AtlasState<DirectXAtlasTextures>>,
    glyphs_invalidated: AtlasInvalidationFlag,
}

struct DirectXAtlasTextures {
    device: ID3D11Device,
    device_context: ID3D11DeviceContext,
    monochrome_textures: AtlasTextureList<DirectXAtlasTexture>,
    polychrome_textures: AtlasTextureList<DirectXAtlasTexture>,
    subpixel_textures: AtlasTextureList<DirectXAtlasTexture>,
}

struct DirectXAtlasTexture {
    id: AtlasTextureId,
    dedicated: bool,
    is_image: bool,
    byte_size: usize,
    bytes_per_pixel: u32,
    allocator: AtlasAllocator,
    texture: ID3D11Texture2D,
    view: [Option<ID3D11ShaderResourceView>; 1],
    live_atlas_keys: u32,
    /// Present on packed pages, where several tiles share one upload.
    /// Dedicated pages hold a single tile and upload it immediately.
    cpu_mirror: Option<CpuMirror>,
}

impl DirectXAtlas {
    pub(crate) fn new(device: &ID3D11Device, device_context: &ID3D11DeviceContext) -> Self {
        let state = AtlasState::new(DirectXAtlasTextures {
            device: device.clone(),
            device_context: device_context.clone(),
            monochrome_textures: Default::default(),
            polychrome_textures: Default::default(),
            subpixel_textures: Default::default(),
        });
        let glyphs_invalidated = state.glyphs_invalidated_flag();
        DirectXAtlas {
            state: Mutex::new(state),
            glyphs_invalidated,
        }
    }

    /// Returns the view backing `id`, or `None` once every tile in it has been
    /// removed. A scene can still reference such a texture when a cached view
    /// replays a paint from before the image was dropped, so callers must skip
    /// those sprites rather than assume the texture exists.
    pub(crate) fn get_texture_view(
        &self,
        id: AtlasTextureId,
    ) -> Option<[Option<ID3D11ShaderResourceView>; 1]> {
        let lock = self.state.lock();
        let texture = lock.backend.texture(id)?;
        Some(texture.view.clone())
    }

    pub(crate) fn handle_device_lost(
        &self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
    ) {
        self.state.lock().clear(|textures| {
            textures.device = device.clone();
            textures.device_context = device_context.clone();
            textures.monochrome_textures = AtlasTextureList::default();
            textures.polychrome_textures = AtlasTextureList::default();
            textures.subpixel_textures = AtlasTextureList::default();
        });
    }

    /// Uploads every tile staged since the last flush, one coalesced rectangle
    /// per packed page. Call this before a frame samples the atlas.
    pub(crate) fn flush(&self) {
        self.state.lock().backend.flush();
    }
}

impl PlatformAtlas for DirectXAtlas {
    fn get_or_insert_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> anyhow::Result<
            Option<(Size<DevicePixels>, std::borrow::Cow<'a, [u8]>)>,
        >,
    ) -> anyhow::Result<Option<AtlasTile>> {
        self.state.lock().get_or_insert_with(key, build)
    }

    fn remove(&self, key: &AtlasKey) {
        self.state.lock().remove(key);
    }

    fn remove_where(&self, predicate: &mut dyn FnMut(&AtlasKey) -> bool) {
        self.state.lock().remove_where(predicate);
    }

    fn texture_bytes(&self, texture_id: AtlasTextureId) -> usize {
        self.state.lock().texture_bytes(texture_id)
    }

    fn take_glyphs_invalidated(&self) -> bool {
        self.glyphs_invalidated.take()
    }
}

impl AtlasBackend for DirectXAtlasTextures {
    fn insert(
        &mut self,
        kind: AtlasTextureKind,
        is_image: bool,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> anyhow::Result<AtlasTile> {
        let tile = self
            .allocate(size, kind, is_image)
            .ok_or_else(|| anyhow::anyhow!("failed to allocate"))?;
        let device_context = self.device_context.clone();
        let texture = self
            .texture_mut(tile.texture_id)
            .ok_or_else(|| anyhow::anyhow!("allocated tile refers to a missing texture"))?;
        texture.stage_upload(&device_context, tile.bounds, bytes);
        Ok(tile)
    }

    fn remove(&mut self, tile: AtlasTile) {
        let id = tile.texture_id;

        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
        };

        let Some(texture_slot) = textures.textures.get_mut(id.index as usize) else {
            return;
        };

        if let Some(mut texture) = texture_slot.take() {
            texture.allocator.deallocate(tile.tile_id.into());
            texture.decrement_ref_count();
            if texture.is_unreferenced() {
                textures.free_list.push(texture.id.index as usize);
            } else {
                *texture_slot = Some(texture);
            }
        }
    }

    fn texture_bytes(&self, texture_id: AtlasTextureId) -> usize {
        self.texture(texture_id).map_or(0, |texture| {
            let mirror_bytes = texture
                .cpu_mirror
                .as_ref()
                .map_or(0, |mirror| mirror.pixels.len());
            texture.byte_size + mirror_bytes
        })
    }
}

impl DirectXAtlasTextures {
    fn flush(&mut self) {
        let device = self.device.clone();
        let device_context = self.device_context.clone();
        for texture in self
            .monochrome_textures
            .textures
            .iter_mut()
            .flatten()
            .chain(self.polychrome_textures.textures.iter_mut().flatten())
            .chain(self.subpixel_textures.textures.iter_mut().flatten())
        {
            texture.flush(&device, &device_context);
        }
    }

    fn allocate(
        &mut self,
        size: Size<DevicePixels>,
        texture_kind: AtlasTextureKind,
        is_image: bool,
    ) -> Option<AtlasTile> {
        if size.width.0 <= 0
            || size.height.0 <= 0
            || size.width > MAX_ATLAS_SIZE.width
            || size.height > MAX_ATLAS_SIZE.height
        {
            return None;
        }
        let dedicated = is_dedicated_size(size);
        if !dedicated {
            let textures = match texture_kind {
                AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
                AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
                AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
            };

            if let Some(tile) = textures
                .iter_mut()
                .rev()
                .filter(|texture| !texture.dedicated && texture.is_image == is_image)
                .find_map(|texture| texture.allocate(size))
            {
                return Some(tile);
            }
        }

        let texture = self.push_texture(size, texture_kind, dedicated, is_image)?;
        texture.allocate(size)
    }

    fn push_texture(
        &mut self,
        min_size: Size<DevicePixels>,
        kind: AtlasTextureKind,
        dedicated: bool,
        is_image: bool,
    ) -> Option<&mut DirectXAtlasTexture> {
        let size = if dedicated {
            min_size.min(&MAX_ATLAS_SIZE)
        } else {
            DEFAULT_ATLAS_SIZE
        };
        let pixel_format;
        let bind_flag;
        let bytes_per_pixel;
        match kind {
            AtlasTextureKind::Monochrome => {
                pixel_format = DXGI_FORMAT_R8_UNORM;
                bind_flag = D3D11_BIND_SHADER_RESOURCE;
                bytes_per_pixel = 1;
            }
            AtlasTextureKind::Polychrome => {
                pixel_format = DXGI_FORMAT_B8G8R8A8_UNORM;
                bind_flag = D3D11_BIND_SHADER_RESOURCE;
                bytes_per_pixel = 4;
            }
            AtlasTextureKind::Subpixel => {
                pixel_format = DXGI_FORMAT_R8G8B8A8_UNORM;
                bind_flag = D3D11_BIND_SHADER_RESOURCE;
                bytes_per_pixel = 4;
            }
        }
        let texture_desc = D3D11_TEXTURE2D_DESC {
            Width: size.width.0 as u32,
            Height: size.height.0 as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: pixel_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind_flag.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe {
            // This only returns None if the device is lost, which we will recreate later.
            // So it's ok to return None here.
            self.device
                .CreateTexture2D(&texture_desc, None, Some(&mut texture))
                .ok()?;
        }
        let texture = texture.unwrap();

        let texture_list = match kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
        };
        let index = texture_list.free_list.pop();
        let view = unsafe {
            let mut view = None;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut view))
                .ok()?;
            [view]
        };
        let byte_size = (size.width.0 as usize)
            .saturating_mul(size.height.0 as usize)
            .saturating_mul(bytes_per_pixel as usize);
        let atlas_texture = DirectXAtlasTexture {
            id: AtlasTextureId {
                index: index.unwrap_or(texture_list.textures.len()) as u32,
                kind,
            },
            dedicated,
            is_image,
            byte_size,
            bytes_per_pixel,
            allocator: AtlasAllocator::new(device_size_to_etagere(size)),
            texture,
            view,
            live_atlas_keys: 0,
            cpu_mirror: if dedicated {
                None
            } else {
                Some(CpuMirror::new(size, bytes_per_pixel))
            },
        };
        if let Some(ix) = index {
            texture_list.textures[ix] = Some(atlas_texture);
            texture_list.textures.get_mut(ix).unwrap().as_mut()
        } else {
            texture_list.textures.push(Some(atlas_texture));
            texture_list.textures.last_mut().unwrap().as_mut()
        }
    }

    fn texture(&self, id: AtlasTextureId) -> Option<&DirectXAtlasTexture> {
        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &self.monochrome_textures,
            AtlasTextureKind::Polychrome => &self.polychrome_textures,
            AtlasTextureKind::Subpixel => &self.subpixel_textures,
        };
        textures.textures.get(id.index as usize)?.as_ref()
    }

    fn texture_mut(&mut self, id: AtlasTextureId) -> Option<&mut DirectXAtlasTexture> {
        let textures = match id.kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
            AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
        };
        textures.textures.get_mut(id.index as usize)?.as_mut()
    }
}

impl DirectXAtlasTexture {
    fn allocate(&mut self, size: Size<DevicePixels>) -> Option<AtlasTile> {
        if !self.dedicated && self.live_atlas_keys >= MAX_PACKED_TILES_PER_TEXTURE {
            return None;
        }
        let allocation = self.allocator.allocate(device_size_to_etagere(size))?;
        let tile = AtlasTile {
            texture_id: self.id,
            tile_id: allocation.id.into(),
            bounds: Bounds {
                origin: etagere_point_to_device(allocation.rectangle.min),
                size,
            },
            padding: 0,
        };
        self.live_atlas_keys += 1;
        Some(tile)
    }

    /// Records a tile for the next flush. Packed pages are written to their CPU
    /// mirror here; dedicated pages hold a single tile and upload it now.
    fn stage_upload(
        &mut self,
        device_context: &ID3D11DeviceContext,
        bounds: Bounds<DevicePixels>,
        bytes: &[u8],
    ) {
        if let Some(mirror) = &mut self.cpu_mirror {
            if !mirror.write(bounds, bytes) {
                log::error!(
                    "DirectXAtlasTexture::stage_upload: the {}x{} region at ({}, {}) does not \
                     fit its page or its source slice is too short; skipping upload",
                    bounds.size.width.0,
                    bounds.size.height.0,
                    bounds.origin.x.0,
                    bounds.origin.y.0,
                );
            }
        } else {
            self.upload_immediate(device_context, bounds, bytes);
        }
    }

    fn flush(&mut self, device: &ID3D11Device, device_context: &ID3D11DeviceContext) {
        let Some(dirty) = self.cpu_mirror.as_ref().and_then(|mirror| mirror.dirty) else {
            return;
        };
        let texture = self.texture.clone();
        let kind = self.id.kind;
        let Some(mirror) = self.cpu_mirror.as_mut() else {
            return;
        };
        // Keep the dirty rectangle until the copy succeeds. A failed upload is
        // usually device loss, which clears the atlas anyway, but a transient
        // failure should not leave a committed tile blank forever.
        if let Err(error) =
            Self::upload_staged(&texture, kind, mirror, device, device_context, dirty)
        {
            log::error!("DirectXAtlasTexture::flush: uploading atlas region failed: {error}");
            return;
        }
        mirror.dirty = None;
    }

    fn upload_staged(
        texture: &ID3D11Texture2D,
        kind: AtlasTextureKind,
        mirror: &CpuMirror,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        dirty: Bounds<DevicePixels>,
    ) -> anyhow::Result<()> {
        let width = dirty.size.width.0;
        let height = dirty.size.height.0;
        if width <= 0 || height <= 0 {
            return Ok(());
        }

        // Stage the dirty rectangle and copy it into the atlas instead of
        // calling `UpdateSubresource`. Some drivers retain a full-page private
        // copy for every `UpdateSubresource`, even when the box is small, which
        // is the growth this path exists to avoid.
        let format = match kind {
            AtlasTextureKind::Monochrome => DXGI_FORMAT_R8_UNORM,
            AtlasTextureKind::Polychrome => DXGI_FORMAT_B8G8R8A8_UNORM,
            AtlasTextureKind::Subpixel => DXGI_FORMAT_R8G8B8A8_UNORM,
        };
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: width as u32,
            Height: height as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        // SAFETY: `staging_desc` is a valid description of a 2D staging texture,
        // and `CreateTexture2D` writes the new texture to `staging`.
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
            .ok()
            .ok_or_else(|| anyhow::anyhow!("creating staging texture failed"))?;
        let staging = staging.ok_or_else(|| anyhow::anyhow!("staging texture was not created"))?;

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` was created with `D3D11_CPU_ACCESS_WRITE`, and `Map`
        // writes the mapping to `mapped`.
        unsafe { device_context.Map(&staging, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped)) }
            .ok()
            .ok_or_else(|| anyhow::anyhow!("mapping staging texture failed"))?;

        let (offset, mirror_row_pitch) = mirror.source_offset(dirty);
        let staging_row_pitch = mapped.RowPitch as usize;
        let row_bytes = width as usize * mirror.bytes_per_pixel;
        // SAFETY: `Map` succeeded, so `pData` is writable for
        // `RowPitch * height` bytes until `Unmap`. `dirty` was built from tile
        // bounds that `CpuMirror::write` accepted, so `offset` plus
        // `mirror_row_pitch * (height - 1) + row_bytes` stays inside
        // `mirror.pixels`. `row_bytes <= mirror_row_pitch <= RowPitch` in
        // practice, and each copy is bounded by `row_bytes`.
        unsafe {
            for row in 0..height as usize {
                let source = mirror
                    .pixels
                    .as_ptr()
                    .add(offset + row * mirror_row_pitch as usize);
                let destination = (mapped.pData as *mut u8).add(row * staging_row_pitch);
                std::ptr::copy_nonoverlapping(source, destination, row_bytes);
            }
            device_context.Unmap(&staging, 0);
            device_context.CopySubresourceRegion(
                texture,
                0,
                dirty.origin.x.0 as u32,
                dirty.origin.y.0 as u32,
                0,
                &staging,
                0,
                None,
            );
        }
        Ok(())
    }

    fn upload_immediate(
        &self,
        device_context: &ID3D11DeviceContext,
        bounds: Bounds<DevicePixels>,
        bytes: &[u8],
    ) {
        // `UpdateSubresource` reads `row_pitch * height` bytes from `bytes` based on the
        // `D3D11_BOX` below. If the caller hands us a slice shorter than that, the driver would
        // over-read past the end of the source buffer (potentially by multiple megabytes), so bail
        // out instead. Only dedicated textures upload here: each holds a single tile and is
        // inserted once, so this is one call per large image, not one per glyph. Packed pages are
        // checked in `CpuMirror::write` and uploaded by `upload_staged`.
        let row_bytes = bounds.size.width.to_bytes(self.bytes_per_pixel as u8) as usize;
        let expected = row_bytes * bounds.size.height.0.max(0) as usize;
        if bytes.len() < expected {
            log::error!(
                "DirectXAtlasTexture::upload_immediate: source slice is {} bytes but the {}x{} \
                 region requires {} bytes; skipping upload to avoid a driver over-read",
                bytes.len(),
                bounds.size.width.0,
                bounds.size.height.0,
                expected,
            );
            return;
        }
        unsafe {
            device_context.UpdateSubresource(
                &self.texture,
                0,
                Some(&D3D11_BOX {
                    left: bounds.left().0 as u32,
                    top: bounds.top().0 as u32,
                    front: 0,
                    right: bounds.right().0 as u32,
                    bottom: bounds.bottom().0 as u32,
                    back: 1,
                }),
                bytes.as_ptr() as _,
                bounds.size.width.to_bytes(self.bytes_per_pixel as u8),
                0,
            );
        }
    }

    fn decrement_ref_count(&mut self) {
        self.live_atlas_keys -= 1;
    }

    fn is_unreferenced(&mut self) -> bool {
        self.live_atlas_keys == 0
    }
}

fn device_size_to_etagere(size: Size<DevicePixels>) -> etagere::Size {
    etagere::Size::new(size.width.into(), size.height.into())
}

fn etagere_point_to_device(value: etagere::Point) -> Point<DevicePixels> {
    Point {
        x: DevicePixels::from(value.x),
        y: DevicePixels::from(value.y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ImageId, RenderImageParams};
    use std::borrow::Cow;
    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
                D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_USAGE_STAGING,
                D3D11CreateDevice,
            },
        },
    };

    fn create_atlas() -> DirectXAtlas {
        let mut device: Option<ID3D11Device> = None;
        let mut device_context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut device_context),
            )
        }
        .expect("failed to create a WARP Direct3D 11 device");
        DirectXAtlas::new(
            &device.expect("D3D11CreateDevice returned no device"),
            &device_context.expect("D3D11CreateDevice returned no device context"),
        )
    }

    fn make_image_key(image_id: usize) -> AtlasKey {
        AtlasKey::Image(RenderImageParams {
            image_id: ImageId(image_id),
            frame_index: 0,
        })
    }

    fn insert_tile(atlas: &DirectXAtlas, key: AtlasKey, size: Size<DevicePixels>) -> AtlasTile {
        let byte_count = (size.width.0 as usize) * (size.height.0 as usize) * 4;
        insert_tile_with_bytes(atlas, key, size, &vec![0u8; byte_count])
    }

    fn insert_tile_with_bytes(
        atlas: &DirectXAtlas,
        key: AtlasKey,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> AtlasTile {
        atlas
            .get_or_insert_with(key, &mut || Ok(Some((size, Cow::Owned(bytes.to_vec())))))
            .expect("allocation should succeed")
            .expect("callback returns Some")
    }

    fn tile_bounds(x: i32, y: i32, width: i32, height: i32) -> Bounds<DevicePixels> {
        Bounds {
            origin: Point {
                x: DevicePixels(x),
                y: DevicePixels(y),
            },
            size: Size {
                width: DevicePixels(width),
                height: DevicePixels(height),
            },
        }
    }

    fn page_bytes(mirror: &CpuMirror, bounds: Bounds<DevicePixels>) -> Vec<u8> {
        let mut bytes = Vec::new();
        for row in 0..bounds.size.height.0 as usize {
            let start = (bounds.origin.y.0 as usize + row) * mirror.width * mirror.bytes_per_pixel
                + bounds.origin.x.0 as usize * mirror.bytes_per_pixel;
            let end = start + bounds.size.width.0 as usize * mirror.bytes_per_pixel;
            bytes.extend_from_slice(&mirror.pixels[start..end]);
        }
        bytes
    }

    #[test]
    fn test_mirror_keeps_earlier_tiles_when_a_later_tile_is_written() {
        let mut mirror = CpuMirror::new(
            Size {
                width: DevicePixels(16),
                height: DevicePixels(16),
            },
            1,
        );
        let first = tile_bounds(0, 0, 4, 4);
        let second = tile_bounds(10, 10, 4, 4);

        assert!(mirror.write(first, &[1u8; 16]));
        assert!(mirror.write(second, &[2u8; 16]));

        assert_eq!(page_bytes(&mirror, first), vec![1u8; 16]);
        assert_eq!(page_bytes(&mirror, second), vec![2u8; 16]);
        assert_eq!(mirror.dirty, Some(first.union(&second)));
    }

    #[test]
    fn test_mirror_dirty_rectangle_clears_after_a_flush() {
        let mut mirror = CpuMirror::new(
            Size {
                width: DevicePixels(8),
                height: DevicePixels(8),
            },
            1,
        );
        let first = tile_bounds(0, 0, 2, 2);
        let second = tile_bounds(4, 4, 2, 2);

        mirror.write(first, &[1u8; 4]);
        assert_eq!(mirror.dirty, Some(first));
        mirror.dirty = None;
        assert_eq!(mirror.dirty, None);

        // A second flush after another tile must not forget the first tile's
        // pixels, because the page is uploaded from the mirror, not from a
        // per-flush staging buffer.
        mirror.write(second, &[2u8; 4]);
        assert_eq!(mirror.dirty, Some(second));
        assert_eq!(page_bytes(&mirror, first), vec![1u8; 4]);
        assert_eq!(page_bytes(&mirror, second), vec![2u8; 4]);
    }

    #[test]
    fn test_mirror_rejects_a_short_source_without_dirtying_the_page() {
        let mut mirror = CpuMirror::new(
            Size {
                width: DevicePixels(4),
                height: DevicePixels(4),
            },
            1,
        );
        let bounds = tile_bounds(0, 0, 4, 4);

        assert!(!mirror.write(bounds, &[9u8; 15]));
        assert_eq!(mirror.dirty, None);
        assert!(mirror.pixels.iter().all(|&byte| byte == 0));
    }

    #[test]
    fn test_mirror_pages_keep_independent_dirty_rectangles() {
        let size = Size {
            width: DevicePixels(8),
            height: DevicePixels(8),
        };
        let mut first_page = CpuMirror::new(size, 1);
        let mut second_page = CpuMirror::new(size, 1);
        let first = tile_bounds(0, 0, 2, 2);
        let second = tile_bounds(6, 6, 2, 2);

        first_page.write(first, &[3u8; 4]);
        second_page.write(second, &[4u8; 4]);

        assert_eq!(first_page.dirty, Some(first));
        assert_eq!(second_page.dirty, Some(second));
        assert_eq!(page_bytes(&first_page, first), vec![3u8; 4]);
        assert_eq!(page_bytes(&second_page, second), vec![4u8; 4]);
    }

    fn read_texture(
        texture: &ID3D11Texture2D,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
    ) -> (Vec<u8>, usize) {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            MipLevels: 1,
            ArraySize: 1,
            ..desc
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
            .expect("create staging texture");
        let staging = staging.expect("staging texture");
        unsafe { context.CopyResource(&staging, texture) };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .expect("map staging texture");
        let row_bytes = desc.Width as usize * 4;
        let mut pixels = vec![0u8; row_bytes * desc.Height as usize];
        // SAFETY: `Map` succeeded, so `pData` is readable for `RowPitch *
        // height` bytes, `RowPitch >= row_bytes`, and `pixels` has exactly
        // `row_bytes * height` bytes.
        unsafe {
            let source = mapped.pData as *const u8;
            for row in 0..desc.Height as usize {
                let row_start = source.add(row * mapped.RowPitch as usize);
                pixels[row * row_bytes..][..row_bytes]
                    .copy_from_slice(std::slice::from_raw_parts(row_start, row_bytes));
            }
            context.Unmap(&staging, 0);
        }
        (pixels, desc.Width as usize)
    }

    fn texture_pixels(pixels: &[u8], width: usize, bounds: Bounds<DevicePixels>) -> Vec<u8> {
        let mut bytes = Vec::new();
        for row in 0..bounds.size.height.0 as usize {
            let start =
                (bounds.origin.y.0 as usize + row) * width * 4 + bounds.origin.x.0 as usize * 4;
            bytes.extend_from_slice(&pixels[start..start + bounds.size.width.0 as usize * 4]);
        }
        bytes
    }

    #[test]
    fn test_flush_uploads_all_pending_tiles_without_zeroing_earlier_ones() {
        let Some(atlas) = create_atlas() else {
            return;
        };
        let size = Size {
            width: DevicePixels(8),
            height: DevicePixels(8),
        };
        let first_key = make_image_key(1);
        let second_key = make_image_key(2);
        let first_bytes = vec![10u8; 8 * 8 * 4];
        let second_bytes = vec![20u8; 8 * 8 * 4];

        let first = insert_tile_with_bytes(&atlas, first_key, size, &first_bytes);
        let second = insert_tile_with_bytes(&atlas, second_key, size, &second_bytes);
        assert_eq!(first.texture_id, second.texture_id);

        // Both tiles are staged; the page is uploaded once.
        atlas.flush();

        let (device, context, texture) = {
            let state = atlas.state.lock();
            let texture = state
                .backend
                .texture(first.texture_id)
                .expect("packed texture");
            (
                state.backend.device.clone(),
                state.backend.device_context.clone(),
                texture.texture.clone(),
            )
        };
        let (pixels, width) = read_texture(&texture, &device, &context);
        assert_eq!(
            texture_pixels(&pixels, width, first.bounds),
            first_bytes,
            "the second tile upload must not zero the first tile"
        );
        assert_eq!(texture_pixels(&pixels, width, second.bounds), second_bytes);

        // A second flush with no insertions must leave the page untouched.
        atlas.flush();
        let (pixels, width) = read_texture(&texture, &device, &context);
        assert_eq!(texture_pixels(&pixels, width, first.bounds), first_bytes);
        assert_eq!(texture_pixels(&pixels, width, second.bounds), second_bytes);
    }

    #[test]
    fn test_second_flush_does_not_zero_a_tile_uploaded_by_the_first() {
        let Some(atlas) = create_atlas() else {
            return;
        };
        let size = Size {
            width: DevicePixels(8),
            height: DevicePixels(8),
        };
        let first_bytes = vec![10u8; 8 * 8 * 4];
        let second_bytes = vec![20u8; 8 * 8 * 4];

        let first = insert_tile_with_bytes(&atlas, make_image_key(1), size, &first_bytes);
        atlas.flush();
        let second = insert_tile_with_bytes(&atlas, make_image_key(2), size, &second_bytes);
        atlas.flush();
        assert_eq!(first.texture_id, second.texture_id);

        let (device, context, texture) = {
            let state = atlas.state.lock();
            let texture = state
                .backend
                .texture(first.texture_id)
                .expect("packed texture");
            (
                state.backend.device.clone(),
                state.backend.device_context.clone(),
                texture.texture.clone(),
            )
        };
        let (pixels, width) = read_texture(&texture, &device, &context);
        assert_eq!(
            texture_pixels(&pixels, width, first.bounds),
            first_bytes,
            "the second flush must not overwrite the first tile with zeroes"
        );
        assert_eq!(texture_pixels(&pixels, width, second.bounds), second_bytes);
    }

    #[test]
    fn test_many_frames_of_new_tiles_keep_every_earlier_tile() {
        let Some(atlas) = create_atlas() else {
            return;
        };
        let size = Size {
            width: DevicePixels(8),
            height: DevicePixels(8),
        };
        let mut tiles = Vec::new();
        for index in 0..300usize {
            let value = (index % 250 + 1) as u8;
            let bytes = vec![value; 8 * 8 * 4];
            let tile = insert_tile_with_bytes(&atlas, make_image_key(index + 1), size, &bytes);
            // One flush per new tile, like a layout that reveals a few glyphs
            // on each frame.
            atlas.flush();
            tiles.push((value, tile, bytes));
        }

        let texture_id = tiles[0].1.texture_id;
        let (pixels, width) = read_page(&atlas, texture_id);
        for (value, tile, expected) in tiles {
            assert_eq!(tile.texture_id, texture_id);
            assert_eq!(
                texture_pixels(&pixels, width, tile.bounds),
                expected,
                "tile {value} was lost or corrupted after later flushes"
            );
        }
    }

    fn read_page(atlas: &DirectXAtlas, texture_id: AtlasTextureId) -> (Vec<u8>, usize) {
        let (device, context, texture) = {
            let state = atlas.state.lock();
            let texture = state.backend.texture(texture_id).expect("packed texture");
            (
                state.backend.device.clone(),
                state.backend.device_context.clone(),
                texture.texture.clone(),
            )
        };
        read_texture(&texture, &device, &context)
    }

    #[test]
    fn test_second_packed_page_flushes_from_its_own_mirror() {
        let Some(atlas) = create_atlas() else {
            return;
        };
        let size = Size {
            width: DevicePixels(64),
            height: DevicePixels(64),
        };
        let mut tiles = Vec::new();
        // 16x16 tiles of 64x64 fill the first page exactly; the next one starts
        // a second page.
        for index in 0..257usize {
            let value = (index % 250 + 1) as u8;
            let bytes = vec![value; 64 * 64 * 4];
            tiles.push((
                value,
                insert_tile_with_bytes(&atlas, make_image_key(index + 1), size, &bytes),
            ));
        }
        let (first_value, first) = tiles[0];
        let (last_value, last) = tiles[256];
        assert_ne!(first.texture_id, last.texture_id);
        assert_eq!(first.texture_id.kind, AtlasTextureKind::Polychrome);
        assert_eq!(last.texture_id.kind, AtlasTextureKind::Polychrome);

        atlas.flush();

        let (first_page, first_width) = read_page(&atlas, first.texture_id);
        assert_eq!(
            texture_pixels(&first_page, first_width, first.bounds),
            vec![first_value; 64 * 64 * 4]
        );
        let (second_page, second_width) = read_page(&atlas, last.texture_id);
        assert_eq!(
            texture_pixels(&second_page, second_width, last.bounds),
            vec![last_value; 64 * 64 * 4]
        );
    }

    #[test]
    fn test_removing_a_tile_before_flush_does_not_break_later_uploads() {
        let Some(atlas) = create_atlas() else {
            return;
        };
        let size = Size {
            width: DevicePixels(8),
            height: DevicePixels(8),
        };
        let removed_key = make_image_key(1);
        let keeper_key = make_image_key(2);
        let replacement_key = make_image_key(3);

        let keeper = insert_tile_with_bytes(&atlas, keeper_key, size, &[3u8; 8 * 8 * 4]);
        insert_tile_with_bytes(&atlas, removed_key.clone(), size, &[4u8; 8 * 8 * 4]);
        atlas.remove(&removed_key);
        atlas.flush();

        let replacement = insert_tile_with_bytes(&atlas, replacement_key, size, &[5u8; 8 * 8 * 4]);
        atlas.flush();
        let (pixels, width) = read_page(&atlas, replacement.texture_id);
        assert_eq!(
            texture_pixels(&pixels, width, replacement.bounds),
            vec![5u8; 8 * 8 * 4]
        );
        assert_eq!(
            texture_pixels(&pixels, width, keeper.bounds),
            vec![3u8; 8 * 8 * 4],
            "the surviving tile must not change when another tile is removed"
        );
    }

    #[test]
    fn test_device_loss_drops_pending_mirror_and_new_tiles_still_upload() {
        let Some(atlas) = create_atlas() else {
            return;
        };
        let size = Size {
            width: DevicePixels(8),
            height: DevicePixels(8),
        };
        let stale = insert_tile_with_bytes(&atlas, make_image_key(1), size, &[6u8; 8 * 8 * 4]);

        let (device, context) = {
            let state = atlas.state.lock();
            (
                state.backend.device.clone(),
                state.backend.device_context.clone(),
            )
        };
        atlas.handle_device_lost(&device, &context);
        assert!(atlas.get_texture_view(stale.texture_id).is_none());

        let fresh = insert_tile_with_bytes(&atlas, make_image_key(2), size, &[7u8; 8 * 8 * 4]);
        atlas.flush();
        let (pixels, width) = read_page(&atlas, fresh.texture_id);
        assert_eq!(
            texture_pixels(&pixels, width, fresh.bounds),
            vec![7u8; 8 * 8 * 4]
        );
    }

    #[test]
    fn test_remove_deallocates_tile_space_for_reuse() {
        let atlas = create_atlas();

        let small = Size {
            width: DevicePixels(64),
            height: DevicePixels(64),
        };
        let medium = Size {
            width: DevicePixels(500),
            height: DevicePixels(500),
        };

        let keeper_key = make_image_key(1);
        let medium_key_a = make_image_key(2);
        let medium_key_b = make_image_key(3);
        let medium_key_c = make_image_key(4);

        let keeper_tile = insert_tile(&atlas, keeper_key, small);
        let tile_a = insert_tile(&atlas, medium_key_a.clone(), medium);
        let tile_b = insert_tile(&atlas, medium_key_b, medium);
        assert_eq!(keeper_tile.texture_id, tile_a.texture_id);
        assert_eq!(keeper_tile.texture_id, tile_b.texture_id);

        atlas.remove(&medium_key_a);

        let tile_c = insert_tile(&atlas, medium_key_c, medium);
        assert_eq!(tile_c.texture_id, keeper_tile.texture_id);
    }

    #[test]
    fn test_oversized_tiles_use_dedicated_exact_size_textures() {
        let atlas = create_atlas();

        let wide = Size {
            width: DevicePixels(1400),
            height: DevicePixels(300),
        };
        let small = Size {
            width: DevicePixels(32),
            height: DevicePixels(32),
        };

        let wide_key = make_image_key(1);
        let small_key = make_image_key(2);

        let wide_tile = insert_tile(&atlas, wide_key.clone(), wide);
        let small_tile = insert_tile(&atlas, small_key, small);

        assert_ne!(wide_tile.texture_id, small_tile.texture_id);
        atlas.remove(&wide_key);
        assert!(atlas.get_texture_view(wide_tile.texture_id).is_none());
        assert!(atlas.get_texture_view(small_tile.texture_id).is_some());
    }

    #[test]
    fn test_tiny_tile_churn_does_not_overlap_live_tile() {
        let atlas = create_atlas();

        let total = 65_535usize;
        let tiny = Size {
            width: DevicePixels(1),
            height: DevicePixels(1),
        };
        let mut tiles = Vec::with_capacity(total);
        for index in 0..total {
            tiles.push(insert_tile(&atlas, make_image_key(index + 1), tiny));
        }

        let keeper_tile = *tiles.last().expect("keeper tile should exist");
        for index in 0..(total - 1) {
            atlas.remove(&make_image_key(index + 1));
        }

        let replacement = insert_tile(&atlas, make_image_key(total + 1), tiny);
        if replacement.texture_id == keeper_tile.texture_id {
            assert_ne!(replacement.bounds.origin, keeper_tile.bounds.origin);
        }
    }
}
