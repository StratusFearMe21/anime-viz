//! GPU-resident scene output and BT.709 RGBA → NV12 conversion.

use bevy::{
    asset::RenderAssetUsages,
    camera::{ImageRenderTarget, RenderTarget},
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        render_asset::RenderAssets,
        render_resource::{
            BindGroup, BindGroupEntry, BindGroupLayoutEntry, BindingResource, BindingType,
            CommandEncoderDescriptor, Extent3d, LoadOp, Operations, RenderPassColorAttachment,
            RenderPassDescriptor, ShaderStages, StoreOp, TextureDimension, TextureFormat,
            TextureSampleType, TextureUsages, TextureViewDescriptor, TextureViewDimension,
        },
        renderer::{RenderContext, RenderDevice, RenderGraph, RenderGraphSystems, RenderQueue},
        texture::GpuImage,
    },
};
use gpu_video::{
    VideoTexture, WgpuRgbaToNv12Converter,
    parameters::{ColorRange, ColorSpace, WgpuConverterParameters},
};

use super::Resolution;

pub(super) struct FrameCapture {
    image: Handle<Image>,
}

#[derive(Resource)]
struct GpuConversion {
    image: Handle<Image>,
    converter: WgpuRgbaToNv12Converter,
    // One NV12 texture on Vulkan, or two IOSurface-backed planes on Metal.
    output: Option<VideoTexture>,
    input: Option<BindGroup>,
    ready: bool,
}

impl FrameCapture {
    pub fn new(app: &mut App, resolution: Resolution) -> Result<Self, String> {
        let limits = app
            .sub_app(RenderApp)
            .world()
            .resource::<RenderDevice>()
            .limits();
        if resolution.width > limits.max_texture_dimension_2d
            || resolution.height > limits.max_texture_dimension_2d
        {
            return Err("Requested resolution exceeds this GPU's texture size limit".into());
        }
        let size = Extent3d {
            width: resolution.width,
            height: resolution.height,
            depth_or_array_layers: 1,
        };
        let mut image = Image::new_uninit(
            size,
            TextureDimension::D2,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        );
        image.texture_descriptor.usage =
            TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT;
        // Rendering uses the sRGB view. Conversion samples the same image bits
        // through an unorm view so hardware does not linearize gamma-encoded RGB.
        image.texture_descriptor.view_formats =
            &[TextureFormat::Rgba8UnormSrgb, TextureFormat::Rgba8Unorm];
        #[cfg(test)]
        {
            image.texture_descriptor.usage |= TextureUsages::COPY_SRC;
        }
        let image = app.world_mut().resource_mut::<Assets<Image>>().add(image);
        let render = app.sub_app_mut(RenderApp);
        let device = render.world().resource::<RenderDevice>();
        let converter = WgpuRgbaToNv12Converter::new(
            device.wgpu_device(),
            WgpuConverterParameters {
                color_space: ColorSpace::BT709,
                color_range: ColorRange::Limited,
            },
        )
        .map_err(|error| format!("Create GPU color converter: {error}"))?;
        render.insert_resource(GpuConversion {
            image: image.clone(),
            converter,
            output: None,
            input: None,
            ready: false,
        });
        render.add_systems(
            Render,
            convert_frame
                .after(RenderSystems::Render)
                .before(RenderSystems::Cleanup),
        );
        render.add_systems(
            RenderGraph,
            clear_target
                .in_set(RenderGraphSystems::Begin)
                .before(RenderGraphSystems::Render),
        );
        Ok(Self { image })
    }

    pub fn attach_to_cameras(&self, app: &mut App, scale_factor: f32) {
        let world = app.world_mut();
        for mut target in world.query::<&mut RenderTarget>().iter_mut(world) {
            *target = RenderTarget::Image(ImageRenderTarget {
                handle: self.image.clone(),
                scale_factor,
            });
        }
    }

    pub fn set_output(&self, app: &mut App, output: Option<VideoTexture>) {
        let mut conversion = app
            .sub_app_mut(RenderApp)
            .world_mut()
            .resource_mut::<GpuConversion>();
        conversion.output = output;
        conversion.ready = false;
    }

    pub fn finish_frame(&self, app: &mut App) -> Result<(), String> {
        // Release the render world's reference before the encoder takes ownership.
        let mut conversion = app
            .sub_app_mut(RenderApp)
            .world_mut()
            .resource_mut::<GpuConversion>();
        conversion.output = None;
        if !conversion.ready {
            return Err("Render target was not available for GPU conversion".into());
        }
        Ok(())
    }

    /// Only the GPU smoke test reads pixels; production export never maps frames.
    #[cfg(test)]
    pub fn read_rgba(&self, app: &mut App) -> Result<Vec<u8>, String> {
        use bevy::render::render_resource::{
            BufferDescriptor, BufferUsages, MapMode, PollType, TexelCopyBufferInfo,
            TexelCopyBufferLayout,
        };
        let render = app.sub_app(RenderApp);
        let device = render.world().resource::<RenderDevice>();
        let queue = render.world().resource::<RenderQueue>();
        let images = render.world().resource::<RenderAssets<GpuImage>>();
        let image = images.get(&self.image).ok_or("Missing GPU scene image")?;
        let size = image.texture_descriptor.size;
        let row = size.width as usize * 4;
        let padded_row = RenderDevice::align_copy_bytes_per_row(row);
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("Export test only"),
            size: padded_row as u64 * u64::from(size.height),
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            image.texture.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row as u32),
                    rows_per_image: None,
                },
            },
            size,
        );
        queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        slice.map_async(MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        device
            .poll(PollType::wait_indefinitely())
            .map_err(|error| error.to_string())?;
        receiver
            .recv()
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        let pixels = slice
            .get_mapped_range()
            .map_err(|error| error.to_string())?;
        let rgba = pixels
            .chunks_exact(padded_row)
            .flat_map(|line| line[..row].iter().copied())
            .collect();
        drop(pixels);
        buffer.unmap();
        Ok(rgba)
    }
}

fn clear_target(
    conversion: Res<GpuConversion>,
    images: Res<RenderAssets<GpuImage>>,
    mut context: RenderContext,
) {
    let Some(image) = images.get(&conversion.image) else {
        return;
    };
    context
        .command_encoder()
        .begin_render_pass(&RenderPassDescriptor {
            label: Some("Oscili export target clear"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &image.texture_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(LinearRgba::BLACK.into()),
                    store: StoreOp::Store,
                },
            })],
            ..default()
        });
}

fn convert_frame(
    mut conversion: ResMut<GpuConversion>,
    images: Res<RenderAssets<GpuImage>>,
    device: Res<RenderDevice>,
    queue: Res<RenderQueue>,
) {
    conversion.ready = false;
    if conversion.output.is_none() {
        return;
    }
    let Some(image) = images.get(&conversion.image) else {
        return;
    };
    if conversion.input.is_none() {
        let view = image.texture.create_view(&TextureViewDescriptor {
            format: Some(TextureFormat::Rgba8Unorm),
            ..default()
        });
        // Explicit wgpu layouts are structurally compatible. This is the
        // converter's public RGBA texture binding, with an unorm input view to
        // retain display RGB values rather than apply a second gamma transform.
        let layout = device.create_bind_group_layout(
            Some("Oscili RGB converter input"),
            &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        );
        conversion.input = Some(device.create_bind_group(
            Some("Oscili gamma-encoded RGB"),
            &layout,
            &[BindGroupEntry {
                binding: 0,
                resource: BindingResource::TextureView(&view),
            }],
        ));
    }
    let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor {
        label: Some("Oscili GPU RGB to NV12"),
    });
    conversion.converter.convert(
        &mut encoder,
        conversion.input.as_ref().unwrap(),
        conversion.output.as_ref().unwrap(),
    );
    queue.submit([encoder.finish()]);
    conversion.ready = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::render::{camera::camera_system, texture::ManualTextureViews};

    #[test]
    fn capture_scale_changes_the_logical_camera_viewport() {
        let mut app = App::new();
        app.add_plugins((AssetPlugin::default(), WindowPlugin::default()))
            .init_asset::<Image>()
            .init_resource::<ManualTextureViews>()
            .add_systems(PostUpdate, camera_system);
        let image = app
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .add(Image::new_target_texture(
                320,
                180,
                TextureFormat::Rgba8UnormSrgb,
                None,
            ));
        let camera = app.world_mut().spawn(Camera2d).id();
        FrameCapture { image }.attach_to_cameras(&mut app, 1.25);
        app.update();

        let camera = app.world().get::<Camera>(camera).unwrap();
        assert_eq!(
            camera.logical_viewport_size(),
            Some(Vec2::new(256.0, 144.0))
        );
        assert_eq!(camera.physical_viewport_size(), Some(UVec2::new(320, 180)));
    }
}
