use eframe::egui_wgpu::{CallbackResources, CallbackTrait, RenderState, ScreenDescriptor};
use eframe::wgpu;
use lanremote_platform::CpuNv12Frame;
#[cfg(target_os = "macos")]
use lanremote_platform::macos::MacosNv12Surface;
#[cfg(target_os = "macos")]
use metal::foreign_types::ForeignType;
#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

static CPU_UPLOAD_COUNT: AtomicU64 = AtomicU64::new(0);
static CPU_UPLOAD_US_TOTAL: AtomicU64 = AtomicU64::new(0);

pub fn take_cpu_upload_stats() -> (u64, u64) {
    (
        CPU_UPLOAD_COUNT.swap(0, Ordering::Relaxed),
        CPU_UPLOAD_US_TOTAL.swap(0, Ordering::Relaxed),
    )
}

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

fn yuv_to_rgb(y: f32, uv_raw: vec2<f32>) -> vec3<f32> {
    let uv = uv_raw - vec2<f32>(0.5, 0.5);
    // BT.709 video-range YCbCr -> RGB
    let y_s = 1.16438356 * (y - (16.0 / 255.0));
    let r = y_s + 1.79274107 * uv.y;
    let g = y_s - 0.21324861 * uv.x - 0.53290933 * uv.y;
    let b = y_s + 2.11240179 * uv.x;
    return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn sample_nv12_rgb_level(uv_coord: vec2<f32>, chroma_offset_x: f32) -> vec3<f32> {
    let c = clamp(uv_coord, vec2<f32>(0.0), vec2<f32>(1.0));
    // Left-cosited 4:2:0 chroma compensation shifts sampling slightly right into luma center.
    let uv_c = vec2<f32>(clamp(c.x + chroma_offset_x, 0.0, 1.0), c.y);
    let y = textureSampleLevel(y_tex, samp, c, 0.0).r;
    let uv = textureSampleLevel(uv_tex, samp, uv_c, 0.0).rg;
    return yuv_to_rgb(y, uv);
}

fn sample_nv12_enhanced(uv_coord: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec3<f32> {
    let y_dims = vec2<f32>(textureDimensions(y_tex));
    let texel = vec2<f32>(1.0) / y_dims;
    let chroma_off_x = 0.25 * texel.x;
    let footprint = max(length(dx * y_dims), length(dy * y_dims));

    if (footprint > 1.75) {
        // 4-tap rotated-grid supersampling (RGSS) keeps downscaled text crisp without aliasing.
        let s0 = sample_nv12_rgb_level(uv_coord + 0.125 * dx + 0.375 * dy, chroma_off_x);
        let s1 = sample_nv12_rgb_level(uv_coord - 0.125 * dx - 0.375 * dy, chroma_off_x);
        let s2 = sample_nv12_rgb_level(uv_coord + 0.375 * dx - 0.125 * dy, chroma_off_x);
        let s3 = sample_nv12_rgb_level(uv_coord - 0.375 * dx + 0.125 * dy, chroma_off_x);
        return (s0 + s1 + s2 + s3) * 0.25;
    }

    // 5-tap lightweight contrast-adaptive sharpening (AMD CAS) tuned conservatively for text.
    let c_uv = clamp(uv_coord, vec2<f32>(0.0), vec2<f32>(1.0));
    let c_chroma = vec2<f32>(clamp(c_uv.x + chroma_off_x, 0.0, 1.0), c_uv.y);
    let yc = textureSampleLevel(y_tex, samp, c_uv, 0.0).r;
    let yn = textureSampleLevel(y_tex, samp, clamp(c_uv + vec2<f32>(0.0, -texel.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
    let ys = textureSampleLevel(y_tex, samp, clamp(c_uv + vec2<f32>(0.0,  texel.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
    let yw = textureSampleLevel(y_tex, samp, clamp(c_uv + vec2<f32>(-texel.x, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
    let ye = textureSampleLevel(y_tex, samp, clamp(c_uv + vec2<f32>( texel.x, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).r;
    let uv = textureSampleLevel(uv_tex, samp, c_chroma, 0.0).rg;

    let mn = min(yc, min(min(yn, ys), min(yw, ye)));
    let mx = max(yc, max(max(yn, ys), max(yw, ye)));
    let amp = clamp(min(mn, 1.0 - mx) / max(mx, 1e-4), 0.0, 1.0);
    // Mild desktop sharpness (~0.35) avoids ringing on thin terminal glyphs.
    let peak = -1.0 / mix(8.0, 5.0, 0.35);
    let w = sqrt(amp) * peak;
    let y_sharp = clamp((yc + (yn + ys + yw + ye) * w) / (1.0 + 4.0 * w), 0.0, 1.0);
    return yuv_to_rgb(y_sharp, uv);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let dx = dpdx(in.uv);
    let dy = dpdy(in.uv);
    return vec4<f32>(sample_nv12_enhanced(in.uv, dx, dy), 1.0);
}

@fragment
fn fs_main_srgb(in: VsOut) -> @location(0) vec4<f32> {
    let dx = dpdx(in.uv);
    let dy = dpdy(in.uv);
    return vec4<f32>(srgb_to_linear(sample_nv12_enhanced(in.uv, dx, dy)), 1.0);
}
"#;

pub struct Nv12RenderResources {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    #[cfg(target_os = "macos")]
    last_surface_ptr: usize,
    #[cfg(target_os = "macos")]
    current_bind_group: Option<wgpu::BindGroup>,
    #[cfg(target_os = "macos")]
    _y_tex: Option<wgpu::Texture>,
    #[cfg(target_os = "macos")]
    _uv_tex: Option<wgpu::Texture>,
    // Keep the underlying CVPixelBuffer/IOSurface alive while Metal samples its textures.
    #[cfg(target_os = "macos")]
    _surface_keepalive: Option<MacosNv12Surface>,
    // Persistent cross-platform CPU->GPU NV12 textures (Linux CUDA NVDEC / VA-API / CPU fallback).
    cpu_w: u32,
    cpu_h: u32,
    cpu_last_seq: u64,
    cpu_y_tex: Option<wgpu::Texture>,
    cpu_uv_tex: Option<wgpu::Texture>,
    cpu_bind_group: Option<wgpu::BindGroup>,
}

/// Drop cached NV12 textures and surface keepalives when disconnecting a session.
pub fn reset_nv12_resources(render_state: &RenderState) {
    let mut renderer = render_state.renderer.write();
    if let Some(res) = renderer.callback_resources.get_mut::<Nv12RenderResources>() {
        #[cfg(target_os = "macos")]
        {
            res.last_surface_ptr = 0;
            res.current_bind_group = None;
            res._y_tex = None;
            res._uv_tex = None;
            res._surface_keepalive = None;
        }
        res.cpu_w = 0;
        res.cpu_h = 0;
        res.cpu_last_seq = 0;
        res.cpu_y_tex = None;
        res.cpu_uv_tex = None;
        res.cpu_bind_group = None;
    }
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
            #[cfg(target_os = "macos")]
            last_surface_ptr: 0,
            #[cfg(target_os = "macos")]
            current_bind_group: None,
            #[cfg(target_os = "macos")]
            _y_tex: None,
            #[cfg(target_os = "macos")]
            _uv_tex: None,
            #[cfg(target_os = "macos")]
            _surface_keepalive: None,
            cpu_w: 0,
            cpu_h: 0,
            cpu_last_seq: 0,
            cpu_y_tex: None,
            cpu_uv_tex: None,
            cpu_bind_group: None,
        });
}

/// Cross-platform `egui_wgpu` paint callback uploading a CPU NV12 frame into persistent GPU textures.
pub struct CpuNv12PaintCallback {
    pub frame: Arc<CpuNv12Frame>,
    pub width: u32,
    pub height: u32,
    pub seq: u64,
}

impl CallbackTrait for CpuNv12PaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(res) = callback_resources.get_mut::<Nv12RenderResources>() else {
            return Vec::new();
        };
        if self.width == 0 || self.height == 0 {
            return Vec::new();
        }
        if self.seq == res.cpu_last_seq
            && res.cpu_w == self.width
            && res.cpu_h == self.height
            && res.cpu_bind_group.is_some()
        {
            return Vec::new();
        }

        let uv_w = self.width.div_ceil(2);
        let uv_h = self.height.div_ceil(2);

        if res.cpu_w != self.width
            || res.cpu_h != self.height
            || res.cpu_y_tex.is_none()
            || res.cpu_uv_tex.is_none()
            || res.cpu_bind_group.is_none()
        {
            let y_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("lanremote_cpu_nv12_y"),
                size: wgpu::Extent3d {
                    width: self.width,
                    height: self.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let uv_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("lanremote_cpu_nv12_uv"),
                size: wgpu::Extent3d {
                    width: uv_w,
                    height: uv_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rg8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let uv_view = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lanremote_cpu_nv12_bg"),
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
            res.cpu_w = self.width;
            res.cpu_h = self.height;
            res.cpu_y_tex = Some(y_tex);
            res.cpu_uv_tex = Some(uv_tex);
            res.cpu_bind_group = Some(bg);
        }

        if let (Some(y_tex), Some(uv_tex)) = (res.cpu_y_tex.as_ref(), res.cpu_uv_tex.as_ref()) {
            let uv_min_stride = uv_w.saturating_mul(2);
            if self.frame.y_stride < self.width || self.frame.uv_stride < uv_min_stride {
                return Vec::new();
            }
            let y_needed = (self.frame.y_stride as usize).saturating_mul(self.height as usize);
            let uv_needed = (self.frame.uv_stride as usize).saturating_mul(uv_h as usize);
            if self.frame.y_plane.len() >= y_needed && self.frame.uv_plane.len() >= uv_needed {
                let t0 = Instant::now();
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: y_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &self.frame.y_plane[..y_needed],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(self.frame.y_stride),
                        rows_per_image: Some(self.height),
                    },
                    wgpu::Extent3d {
                        width: self.width,
                        height: self.height,
                        depth_or_array_layers: 1,
                    },
                );
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: uv_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &self.frame.uv_plane[..uv_needed],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(self.frame.uv_stride),
                        rows_per_image: Some(uv_h),
                    },
                    wgpu::Extent3d {
                        width: uv_w,
                        height: uv_h,
                        depth_or_array_layers: 1,
                    },
                );
                res.cpu_last_seq = self.seq;
                CPU_UPLOAD_COUNT.fetch_add(1, Ordering::Relaxed);
                CPU_UPLOAD_US_TOTAL.fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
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
        let Some(bg) = res.cpu_bind_group.as_ref() else {
            return;
        };
        render_pass.set_pipeline(&res.pipeline);
        render_pass.set_bind_group(0, bg, &[]);
        render_pass.draw(0..3, 0..1);
    }
}

/// `egui_wgpu` paint callback rendering an IOSurface-backed NV12 `CVPixelBuffer` directly on GPU.
#[cfg(target_os = "macos")]
pub struct Nv12PaintCallback {
    pub surface: MacosNv12Surface,
    pub width: u32,
    pub height: u32,
}

#[cfg(target_os = "macos")]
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

        let Some((y_raw_ptr, uv_raw_ptr)) =
            (unsafe { self.surface.create_metal_nv12_textures(mtl_dev_ptr) })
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
