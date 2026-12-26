//! Backdrop blur for the Metal renderer.
//!
//! A blur copies the region of the frame it reads, shrinks it, blurs it with
//! two separable Gaussian passes, and draws it back inside its rounded bounds.

use anyhow::{Context as _, Result};
use gpui::{
    BackdropBlur, BackdropBlurParams, BackdropBlurPlan, BackdropBlurScratchSizes, DevicePixels,
    Size,
};
use objc2::{Message, rc::Retained, runtime::ProtocolObject};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder,
    MTLDepthStencilState, MTLDevice, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat,
    MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLSize, MTLStorageMode, MTLStoreAction,
    MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
use std::ptr::NonNull;

pub(crate) struct MetalBlur {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    downsample: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    gaussian: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    composite: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    scratch: Option<BlurScratch>,
}

struct BlurScratch {
    sizes: BackdropBlurScratchSizes,
    copy: Retained<ProtocolObject<dyn MTLTexture>>,
    ping: Retained<ProtocolObject<dyn MTLTexture>>,
    pong: Retained<ProtocolObject<dyn MTLTexture>>,
}

/// The frame a blur draws into.
pub(crate) struct BlurTarget<'a> {
    pub texture: &'a ProtocolObject<dyn MTLTexture>,
    pub depth_texture: &'a ProtocolObject<dyn MTLTexture>,
    /// The depth test the frame's other batches use.
    pub depth_state: &'a ProtocolObject<dyn MTLDepthStencilState>,
    pub size: Size<DevicePixels>,
    /// The depth that batches at the blur's place in the frame are drawn at.
    pub depth: f32,
}

impl MetalBlur {
    pub(crate) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
    ) -> Result<Self> {
        Ok(Self {
            device: device.retain(),
            downsample: build_pipeline(
                device,
                library,
                "blur_downsample",
                "backdrop_blur_fullscreen_vertex",
                "backdrop_blur_downsample_fragment",
                false,
            )?,
            gaussian: build_pipeline(
                device,
                library,
                "blur_gaussian",
                "backdrop_blur_fullscreen_vertex",
                "backdrop_blur_gaussian_fragment",
                false,
            )?,
            composite: build_pipeline(
                device,
                library,
                "blur_composite",
                "backdrop_blur_composite_vertex",
                "backdrop_blur_composite_fragment",
                true,
            )?,
            scratch: None,
        })
    }

    /// Encodes the copy, the blur passes and the composite of one blur.
    pub(crate) fn encode(
        &mut self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        blur: &BackdropBlur,
        target: &BlurTarget<'_>,
    ) -> Result<()> {
        let Some(plan) = blur.plan(target.size) else {
            return Ok(());
        };
        let copy_size = plan.scratch_sizes().copy;
        self.ensure_scratch(&plan, target.texture.pixelFormat())?;
        let scratch = self.scratch.as_ref().context("blur scratch missing")?;
        let passes = plan.pass_params(
            blur,
            target.size,
            scratch.sizes,
            // Every other pipeline blends straight colors, so this matches them.
            false,
        );

        let blit = command_buffer
            .blitCommandEncoder()
            .context("creating blur blit encoder")?;
        // SAFETY: The region lies inside the target, which `plan` clipped it
        // to, and the copy texture is at least that large.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                target.texture,
                0,
                0,
                MTLOrigin {
                    x: plan.region.origin.x.0 as usize,
                    y: plan.region.origin.y.0 as usize,
                    z: 0,
                },
                MTLSize {
                    width: copy_size.width as usize,
                    height: copy_size.height as usize,
                    depth: 1,
                },
                &scratch.copy,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        blit.endEncoding();

        let shrunk_passes = [
            (&self.downsample, &scratch.copy, &scratch.ping),
            (&self.gaussian, &scratch.ping, &scratch.pong),
            (&self.gaussian, &scratch.pong, &scratch.ping),
        ];
        for ((pipeline, source, destination), params) in shrunk_passes.into_iter().zip(&passes) {
            let descriptor = MTLRenderPassDescriptor::new();
            // SAFETY: Index zero is within the render pass's color attachment array.
            let color = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
            color.setTexture(Some(destination));
            color.setLoadAction(MTLLoadAction::DontCare);
            color.setStoreAction(MTLStoreAction::Store);
            let encoder = command_buffer
                .renderCommandEncoderWithDescriptor(&descriptor)
                .context("creating blur pass encoder")?;
            encoder.setViewport(MTLViewport {
                originX: 0.0,
                originY: 0.0,
                width: plan.shrunk_size.width as f64,
                height: plan.shrunk_size.height as f64,
                znear: 0.0,
                zfar: 1.0,
            });
            encoder.setRenderPipelineState(pipeline);
            set_fragment_params(&encoder, params);
            // SAFETY: The fragment functions read one texture, at index 0, and
            // the fullscreen vertex function takes three vertices without buffers.
            unsafe {
                encoder.setFragmentTexture_atIndex(Some(source), 0);
                encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
            }
            encoder.endEncoding();
        }

        let descriptor = MTLRenderPassDescriptor::new();
        // SAFETY: Index zero is within the render pass's color attachment array.
        let color = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
        color.setTexture(Some(target.texture));
        color.setLoadAction(MTLLoadAction::Load);
        color.setStoreAction(MTLStoreAction::Store);
        let depth = descriptor.depthAttachment();
        depth.setTexture(Some(target.depth_texture));
        depth.setLoadAction(MTLLoadAction::Load);
        depth.setStoreAction(MTLStoreAction::Store);
        let encoder = command_buffer
            .renderCommandEncoderWithDescriptor(&descriptor)
            .context("creating blur composite encoder")?;
        encoder.setViewport(MTLViewport {
            originX: 0.0,
            originY: 0.0,
            width: target.size.width.0 as f64,
            height: target.size.height.0 as f64,
            znear: target.depth as f64,
            zfar: target.depth as f64,
        });
        encoder.setRenderPipelineState(&self.composite);
        encoder.setDepthStencilState(Some(target.depth_state));
        let params = &passes[3];
        set_fragment_params(&encoder, params);
        // SAFETY: Metal copies the parameters, which match `BlurParams`, the only
        // buffer the composite vertex function reads. It takes four vertices.
        unsafe {
            encoder.setVertexBytes_length_atIndex(
                NonNull::from(params).cast(),
                std::mem::size_of::<BackdropBlurParams>(),
                0,
            );
            encoder.setFragmentTexture_atIndex(Some(&scratch.ping), 0);
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, 4);
        }
        encoder.endEncoding();
        Ok(())
    }

    fn ensure_scratch(&mut self, plan: &BackdropBlurPlan, format: MTLPixelFormat) -> Result<()> {
        let current = self
            .scratch
            .as_ref()
            .filter(|scratch| scratch.copy.pixelFormat() == format)
            .map(|scratch| scratch.sizes);
        let sizes = plan.scratch_sizes().grown_from(current);
        if current == Some(sizes) {
            return Ok(());
        }
        let texture = |label: &str, size: Size<u32>, usage: MTLTextureUsage| {
            let descriptor = MTLTextureDescriptor::new();
            // SAFETY: The sizes are at most the frame's size rounded up, which
            // the device supports.
            unsafe {
                descriptor.setWidth(size.width as usize);
                descriptor.setHeight(size.height as usize);
            }
            descriptor.setPixelFormat(format);
            descriptor.setUsage(usage);
            descriptor.setStorageMode(MTLStorageMode::Private);
            self.device
                .newTextureWithDescriptor(&descriptor)
                .with_context(|| format!("allocating {label}"))
        };
        self.scratch = Some(BlurScratch {
            sizes,
            copy: texture("blur copy", sizes.copy, MTLTextureUsage::ShaderRead)?,
            ping: texture(
                "blur ping",
                sizes.shrunk,
                MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead,
            )?,
            pong: texture(
                "blur pong",
                sizes.shrunk,
                MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead,
            )?,
        });
        Ok(())
    }
}

/// Sets the parameters every blur fragment function reads at buffer 0.
fn set_fragment_params(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    params: &BackdropBlurParams,
) {
    // SAFETY: Metal copies `size_of::<BackdropBlurParams>()` bytes from a live
    // reference before returning, and they match `BlurParams` in shaders.metal.
    unsafe {
        encoder.setFragmentBytes_length_atIndex(
            NonNull::from(params).cast(),
            std::mem::size_of::<BackdropBlurParams>(),
            0,
        );
    }
}

fn build_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    label: &str,
    vertex_fn_name: &str,
    fragment_fn_name: &str,
    into_frame: bool,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let vertex_fn = library
        .newFunctionWithName(&NSString::from_str(vertex_fn_name))
        .with_context(|| format!("locating vertex function {vertex_fn_name}"))?;
    let fragment_fn = library
        .newFunctionWithName(&NSString::from_str(fragment_fn_name))
        .with_context(|| format!("locating fragment function {fragment_fn_name}"))?;
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setLabel(Some(&NSString::from_str(label)));
    descriptor.setVertexFunction(Some(vertex_fn.as_ref()));
    descriptor.setFragmentFunction(Some(fragment_fn.as_ref()));
    // SAFETY: Index zero is within the pipeline's color attachment array.
    let color = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    color.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    if into_frame {
        // Blends like the renderer's other pipelines, and has the frame's depth.
        color.setBlendingEnabled(true);
        color.setRgbBlendOperation(MTLBlendOperation::Add);
        color.setAlphaBlendOperation(MTLBlendOperation::Add);
        color.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
        color.setSourceAlphaBlendFactor(MTLBlendFactor::One);
        color.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        color.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        descriptor.setDepthAttachmentPixelFormat(MTLPixelFormat::Depth32Float);
    }
    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .with_context(|| format!("creating {label} render pipeline"))
}
