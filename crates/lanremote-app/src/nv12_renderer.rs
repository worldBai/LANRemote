use eframe::egui_wgpu::{CallbackResources, CallbackTrait, RenderState, ScreenDescriptor};
use eframe::wgpu;
use lanremote_platform::macos::MacosNv12Surface;
use metal::foreign_types::ForeignType;
use std::ffi::c_void;

const NV12_WGSL: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    // Fullscreen triangle covering clip space (-1..1, -1..1).
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var uv_tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

fn sample_nv12_rgb(uv_coord: vec2<f32>) -> vec3<f32> {
    let y = textureSample(y_tex, samp, uv_coord).r;
    let uv = textureSample(uv_tex, samp, uv_coord).rg - vec2<f32>(0.5, 0.5);
    // BT.709 video-range YCbCr -> RGB
    let y_s = 1.16438356 * (y - (16.0 / 255.0));
    let r = y_s + 1.79274107 * uv.y;
    let g = y_s - 0.21324861 * uv.x - 0.53290933 * uv.y;
    let b = y_s + 2.11240179 * uv.x;
    return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(sample_nv12_rgb(in.uv), 1.0);
}

@fragment
fn fs_main_srgb(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(srgb_to_linear(sample_nv12_rgb(in.uv)), 1.0);
}
"#;

pub struct Nv12RenderResources {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    last_surface_ptr: usize,
    current_bind_group: Option<wgpu::BindGroup>,
    _y_tex: Option<wgpu::Texture>,
    _uv_tex: Option<wgpu::Texture>,
    // Keep the underlying CVPixelBuffer/IOSurface alive while Metal samples its textures.
    _surface_keepalive: Option<MacosNv12Surface>,
}

/// Register the zero-copy NV12→RGB Metal/wgpu render pipeline with `egui_wgpu`.
pub fn init_nv12_renderer(render_state: &RenderState) {
    let device = &render_state.device;
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("lanremote_nv12_shader"),
        source: wgpu::ShaderSource::Wgsl(NV12_WGSL.into()),
    });

    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("lanremote_nv12_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    multisampled: false,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    multisampled: false,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("lanremote_nv12_pl"),
        bind_group_layouts: &[&bind_group_layout],
        push_constant_ranges: &[],
    });

    let frag_entry = if render_state.target_format.is_srgb() {
        "fs_main_srgb"
    } else {
        "fs_main"
    };

    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("lanremote_nv12_pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some(frag_entry),
            targets: &[Some(wgpu::ColorTargetState {
                format: render_state.target_format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("lanremote_nv12_sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::FilterMode::Nearest,
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        ..Default::default()
    });

    render_state
        .renderer
        .write()
        .callback_resources
        .insert(Nv12RenderResources {
            pipeline,
            bind_group_layout,
            sampler,
            last_surface_ptr: 0,
            current_bind_group: None,
            _y_tex: None,
            _uv_tex: None,
            _surface_keepalive: None,
        });
}

/// `egui_wgpu` paint callback rendering an IOSurface-backed NV12 `CVPixelBuffer` directly on GPU.
pub struct Nv12PaintCallback {
    pub surface: MacosNv12Surface,
    pub width: u32,
    pub height: u32,
}

impl CallbackTrait for Nv12PaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(res) = callback_resources.get_mut::<Nv12RenderResources>() else {
            return Vec::new();
        };

        let surf_ptr = self.surface.as_ptr() as usize;
        if surf_ptr == 0 || surf_ptr == res.last_surface_ptr {
            return Vec::new();
        }

        let mtl_dev_ptr = unsafe {
            device.as_hal::<wgpu::hal::api::Metal, _, _>(|d| {
                d.map(|hal_dev| hal_dev.raw_device().lock().as_ptr() as *mut c_void)
            })
        };
        let Some(mtl_dev_ptr) = mtl_dev_ptr else {
            return Vec::new();
        };

        let Some((y_raw_ptr, uv_raw_ptr)) = self.surface.create_metal_nv12_textures(mtl_dev_ptr)
        else {
            return Vec::new();
        };

        let uv_w = self.width.div_ceil(2);
        let uv_h = self.height.div_ceil(2);

        let y_tex = unsafe {
            let raw_mtl = metal::Texture::from_ptr(y_raw_ptr as *mut metal::MTLTexture);
            let hal_tex = wgpu::hal::metal::Device::texture_from_raw(
                raw_mtl,
                wgpu::TextureFormat::R8Unorm,
                metal::MTLTextureType::D2,
                1,
                1,
                wgpu::hal::CopyExtent {
                    width: self.width,
                    height: self.height,
                    depth: 1,
                },
            );
            device.create_texture_from_hal::<wgpu::hal::api::Metal>(
                hal_tex,
                &wgpu::TextureDescriptor {
                    label: Some("lanremote_nv12_y"),
                    size: wgpu::Extent3d {
                        width: self.width,
                        height: self.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
            )
        };

        let uv_tex = unsafe {
            let raw_mtl = metal::Texture::from_ptr(uv_raw_ptr as *mut metal::MTLTexture);
            let hal_tex = wgpu::hal::metal::Device::texture_from_raw(
                raw_mtl,
                wgpu::TextureFormat::Rg8Unorm,
                metal::MTLTextureType::D2,
                1,
                1,
                wgpu::hal::CopyExtent {
                    width: uv_w,
                    height: uv_h,
                    depth: 1,
                },
            );
            device.create_texture_from_hal::<wgpu::hal::api::Metal>(
                hal_tex,
                &wgpu::TextureDescriptor {
                    label: Some("lanremote_nv12_uv"),
                    size: wgpu::Extent3d {
                        width: uv_w,
                        height: uv_h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rg8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
            )
        };

        let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let uv_view = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lanremote_nv12_bg"),
            layout: &res.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&uv_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&res.sampler),
                },
            ],
        });

        res.last_surface_ptr = surf_ptr;
        res.current_bind_group = Some(bind_group);
        res._y_tex = Some(y_tex);
        res._uv_tex = Some(uv_tex);
        res._surface_keepalive = Some(self.surface.clone());
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        let Some(res) = callback_resources.get::<Nv12RenderResources>() else {
            return;
        };
        let Some(bg) = res.current_bind_group.as_ref() else {
            return;
        };
        render_pass.set_pipeline(&res.pipeline);
        render_pass.set_bind_group(0, bg, &[]);
        render_pass.draw(0..3, 0..1);
    }
}
