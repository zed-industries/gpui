//! Backdrop blur for the Direct3D 11 renderer.
//!
//! A blur copies the region of the back buffer it reads, shrinks it, blurs it
//! with two separable Gaussian passes, and draws it back inside its rounded
//! bounds.

use std::slice;

use anyhow::{Context, Result};
use gpui::{
    BackdropBlur, BackdropBlurParams, BackdropBlurPlan, BackdropBlurScratchSizes, DevicePixels,
    Size,
};
use windows::Win32::Graphics::{
    Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP},
    Direct3D11::{
        D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
        D3D11_BOX, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_WRITE, D3D11_DEPTH_STENCIL_DESC,
        D3D11_MAP_WRITE_DISCARD, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
        D3D11_VIEWPORT, ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilState,
        ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
        ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
        ID3D11VertexShader,
    },
    Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC},
};

use crate::directx_renderer::shader_resources::{ShaderModule, ShaderStage, shader_bytes};

/// The constant buffer slot, texture slot and sampler slot the blur shaders use.
const PARAMS_SLOT: u32 = 2;
const SOURCE_SLOT: u32 = 4;
const SAMPLER_SLOT: u32 = 0;

pub(crate) struct BlurPipeline {
    fullscreen_vertex: ID3D11VertexShader,
    composite_vertex: ID3D11VertexShader,
    downsample_fragment: ID3D11PixelShader,
    gaussian_fragment: ID3D11PixelShader,
    composite_fragment: ID3D11PixelShader,
    params: ID3D11Buffer,
    /// Depth off, for the passes into the scratch textures.
    no_depth: ID3D11DepthStencilState,
    scratch: Option<BlurScratch>,
}

struct BlurScratch {
    copy: ID3D11Texture2D,
    copy_view: ID3D11ShaderResourceView,
    ping_target: ID3D11RenderTargetView,
    ping_view: ID3D11ShaderResourceView,
    pong_target: ID3D11RenderTargetView,
    pong_view: ID3D11ShaderResourceView,
    sizes: BackdropBlurScratchSizes,
    format: DXGI_FORMAT,
}

/// What the main pass has bound, which a blur draws into and restores.
pub(crate) struct BlurTarget<'a> {
    pub texture: &'a ID3D11Texture2D,
    pub view: &'a ID3D11RenderTargetView,
    pub depth_view: Option<&'a ID3D11DepthStencilView>,
    pub viewport: D3D11_VIEWPORT,
    pub size: Size<DevicePixels>,
    /// The quad pipeline's blend and depth states, which the composite shares.
    pub blend_state: &'a ID3D11BlendState,
    pub depth_state: &'a ID3D11DepthStencilState,
    pub sampler: Option<&'a ID3D11SamplerState>,
    /// The depth that batches at the blur's place in the frame are drawn at.
    pub depth: f32,
}

impl BlurPipeline {
    pub(crate) fn new(device: &ID3D11Device) -> Result<Self> {
        let vertex = |module: ShaderModule| -> Result<ID3D11VertexShader> {
            let bytes = shader_bytes(module, ShaderStage::Vertex)?;
            let mut shader = None;
            // SAFETY: `bytes` is a compiled vertex shader, and the output slot
            // outlives the call.
            unsafe { device.CreateVertexShader(bytes, None, Some(&mut shader))? };
            shader.context("creating blur vertex shader")
        };
        let fragment = |module: ShaderModule| -> Result<ID3D11PixelShader> {
            let bytes = shader_bytes(module, ShaderStage::Fragment)?;
            let mut shader = None;
            // SAFETY: `bytes` is a compiled pixel shader, and the output slot
            // outlives the call.
            unsafe { device.CreatePixelShader(bytes, None, Some(&mut shader))? };
            shader.context("creating blur pixel shader")
        };
        let params = {
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<BackdropBlurParams>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut buffer = None;
            // SAFETY: The descriptor and output slot are valid for the whole call.
            unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer))? };
            buffer.context("creating blur parameter buffer")?
        };
        let no_depth = {
            let desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: false.into(),
                ..Default::default()
            };
            let mut state = None;
            // SAFETY: The descriptor and output slot are valid for the whole call.
            unsafe { device.CreateDepthStencilState(&desc, Some(&mut state))? };
            state.context("creating blur depth state")?
        };
        Ok(Self {
            fullscreen_vertex: vertex(ShaderModule::BackdropBlurDownsample)?,
            composite_vertex: vertex(ShaderModule::BackdropBlurComposite)?,
            downsample_fragment: fragment(ShaderModule::BackdropBlurDownsample)?,
            gaussian_fragment: fragment(ShaderModule::BackdropBlurGaussian)?,
            composite_fragment: fragment(ShaderModule::BackdropBlurComposite)?,
            params,
            no_depth,
            scratch: None,
        })
    }

    /// Blurs the backdrop of `blur` into `target`, then leaves the target,
    /// its depth buffer and its viewport bound again.
    pub(crate) fn draw(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        blur: &BackdropBlur,
        target: &BlurTarget<'_>,
    ) -> Result<()> {
        let Some(plan) = blur.plan(target.size) else {
            return Ok(());
        };
        let mut format = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `GetDesc` writes one description to a live local.
        unsafe { target.texture.GetDesc(&mut format) };
        self.ensure_scratch(device, &plan, format.Format)?;
        let scratch = self.scratch.as_ref().context("blur scratch missing")?;
        let passes = plan.pass_params(
            blur,
            target.size,
            scratch.sizes,
            // Every other pipeline blends straight colors, so this matches them.
            false,
        );

        let region = plan.region;
        // SAFETY: Every resource belongs to the device of `context` and is kept
        // alive by `self` or `target`. `plan` clipped the region to the target, and
        // `ensure_scratch` made the copy texture at least that large.
        unsafe {
            context.CopySubresourceRegion(
                &scratch.copy,
                0,
                0,
                0,
                0,
                target.texture,
                0,
                Some(&D3D11_BOX {
                    left: region.origin.x.0 as u32,
                    top: region.origin.y.0 as u32,
                    front: 0,
                    right: (region.origin.x.0 + region.size.width.0) as u32,
                    bottom: (region.origin.y.0 + region.size.height.0) as u32,
                    back: 1,
                }),
            );

            context.VSSetConstantBuffers(
                PARAMS_SLOT,
                Some(slice::from_ref(&Some(self.params.clone()))),
            );
            context.PSSetConstantBuffers(
                PARAMS_SLOT,
                Some(slice::from_ref(&Some(self.params.clone()))),
            );
            context.PSSetSamplers(SAMPLER_SLOT, Some(&[target.sampler.cloned()]));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.fullscreen_vertex, None);
            context.OMSetBlendState(None, None, 0xFFFFFFFF);
            context.OMSetDepthStencilState(&self.no_depth, 0);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: plan.shrunk_size.width as f32,
                Height: plan.shrunk_size.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
        }

        let shrunk_passes = [
            (
                &self.downsample_fragment,
                &scratch.copy_view,
                &scratch.ping_target,
            ),
            (
                &self.gaussian_fragment,
                &scratch.ping_view,
                &scratch.pong_target,
            ),
            (
                &self.gaussian_fragment,
                &scratch.pong_view,
                &scratch.ping_target,
            ),
        ];
        for ((fragment, source, destination), params) in shrunk_passes.into_iter().zip(&passes) {
            self.write_params(context, params)?;
            // SAFETY: The views and shaders belong to the device of `context`, which
            // holds references to what is bound. The vertex shader reads no buffers.
            unsafe {
                // Unbind the source first, so it isn't bound as both a
                // texture and a target.
                context.PSSetShaderResources(SOURCE_SLOT, Some(&[None]));
                context.OMSetRenderTargets(Some(&[Some(destination.clone())]), None);
                context.PSSetShaderResources(SOURCE_SLOT, Some(&[Some(source.clone())]));
                context.PSSetShader(fragment, None);
                context.Draw(3, 0);
            }
        }

        self.write_params(context, &passes[3])?;
        // SAFETY: As above. The states and views in `target` come from the renderer
        // that owns `context`.
        unsafe {
            context.PSSetShaderResources(SOURCE_SLOT, Some(&[None]));
            context.OMSetRenderTargets(Some(&[Some(target.view.clone())]), target.depth_view);
            context.PSSetShaderResources(SOURCE_SLOT, Some(&[Some(scratch.ping_view.clone())]));
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                MinDepth: target.depth,
                MaxDepth: target.depth,
                ..target.viewport
            }]));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&self.composite_vertex, None);
            context.PSSetShader(&self.composite_fragment, None);
            context.OMSetBlendState(target.blend_state, None, 0xFFFFFFFF);
            context.OMSetDepthStencilState(target.depth_state, 0);
            context.Draw(4, 0);
            context.PSSetShaderResources(SOURCE_SLOT, Some(&[None]));
            context.RSSetViewports(Some(&[target.viewport]));
        }
        Ok(())
    }

    fn write_params(
        &self,
        context: &ID3D11DeviceContext,
        params: &BackdropBlurParams,
    ) -> Result<()> {
        // SAFETY: `D3D11_MAPPED_SUBRESOURCE` is plain data, so zeros are valid.
        // `Map` succeeded before `pData` is written, and the buffer was created as
        // large as `BackdropBlurParams`, the length of `bytes`.
        unsafe {
            let mut mapped = std::mem::zeroed();
            context.Map(
                &self.params,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped),
            )?;
            let bytes = params.as_bytes();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.pData.cast::<u8>(), bytes.len());
            context.Unmap(&self.params, 0);
        }
        Ok(())
    }

    fn ensure_scratch(
        &mut self,
        device: &ID3D11Device,
        plan: &BackdropBlurPlan,
        format: DXGI_FORMAT,
    ) -> Result<()> {
        let current = self
            .scratch
            .as_ref()
            .filter(|scratch| scratch.format == format)
            .map(|scratch| scratch.sizes);
        let sizes = plan.scratch_sizes().grown_from(current);
        if current == Some(sizes) {
            return Ok(());
        }

        let texture = |size: Size<u32>, bind_flags: u32| -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: size.width,
                Height: size.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind_flags,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            // SAFETY: The descriptor and output slot are valid for the whole call.
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
            texture.context("creating blur texture")
        };
        let shader_view = |texture: &ID3D11Texture2D| -> Result<ID3D11ShaderResourceView> {
            let mut view = None;
            // SAFETY: The texture was created on this device with
            // `D3D11_BIND_SHADER_RESOURCE`, and the output slot outlives the call.
            unsafe { device.CreateShaderResourceView(texture, None, Some(&mut view))? };
            view.context("creating blur texture view")
        };
        let target_view = |texture: &ID3D11Texture2D| -> Result<ID3D11RenderTargetView> {
            let mut view = None;
            // SAFETY: The texture was created on this device with
            // `D3D11_BIND_RENDER_TARGET`, and the output slot outlives the call.
            unsafe { device.CreateRenderTargetView(texture, None, Some(&mut view))? };
            view.context("creating blur target view")
        };

        let shader_resource = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        let render_target = D3D11_BIND_RENDER_TARGET.0 as u32;
        let copy = texture(sizes.copy, shader_resource)?;
        let ping = texture(sizes.shrunk, shader_resource | render_target)?;
        let pong = texture(sizes.shrunk, shader_resource | render_target)?;
        self.scratch = Some(BlurScratch {
            copy_view: shader_view(&copy)?,
            ping_target: target_view(&ping)?,
            ping_view: shader_view(&ping)?,
            pong_target: target_view(&pong)?,
            pong_view: shader_view(&pong)?,
            copy,
            sizes,
            format,
        });
        Ok(())
    }
}
