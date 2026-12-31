// SPDX-License-Identifier: MIT OR Apache-2.0
//! Keep native resolution planes per device. Placement, range and opacity
//! belong to the draw, so outputs with different fits share every upload.
use super::{Arc, Fit, Frame, Mutex, Source, Weak};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(super) struct Cache(Mutex<Vec<Planes>>);

struct Planes {
    device: Arc<wgpu::Device>,
    textures: [wgpu::Texture; 3],
    views: [wgpu::TextureView; 3],
    samplers: [wgpu::Sampler; 2],
    bindings: Vec<Arc<Binding>>,
    uploaded: Weak<Frame>,
    pipeline: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
}

struct Binding {
    tile: bool,
    params: wgpu::Buffer,
    group: wgpu::BindGroup,
}

enum Target {
    Loop {
        source: Weak<Source>,
        ctx: egui::Context,
    },
    Control {
        textures: Weak<Cache>,
        visible: Arc<AtomicBool>,
        on_missing_format: Arc<dyn Fn() + Send + Sync>,
    },
}

/// Display size after applying clockwise quarter turns (`0..=3`).
pub fn turned_size(display_width: u32, display_height: u32, rotation: u8) -> [u32; 2] {
    if rotation % 2 == 1 {
        [display_height, display_width]
    } else {
        [display_width, display_height]
    }
}

/// Destination rectangle relative to the area's top-left, and the texture
/// coordinates at its four corners: `[top_left, top_right, bottom_left, bottom_right]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoQuad {
    pub min: [f32; 2],
    pub max: [f32; 2],
    pub uv: [[f32; 2]; 4],
}

/// Place a picture with pre-rotation display shape `display` and `rotation`
/// clockwise quarter turns (`0..=3`) inside `area`.
pub fn video_quad(
    display: [u32; 2],
    rotation: u8,
    area: [f32; 2],
    pixels_per_point: f32,
    fit: Fit,
) -> VideoQuad {
    let turned = turned_size(display[0], display[1], rotation);
    let p = crate::raster_fit::placement(turned, area, pixels_per_point, fit);
    let map = |dx: f32, dy: f32| match rotation % 4 {
        1 => [dy, 1.0 - dx],
        2 => [1.0 - dx, 1.0 - dy],
        3 => [1.0 - dy, dx],
        _ => [dx, dy],
    };
    VideoQuad {
        min: p.min,
        max: p.max,
        uv: [
            map(p.uv.min[0], p.uv.min[1]),
            map(p.uv.max[0], p.uv.min[1]),
            map(p.uv.min[0], p.uv.max[1]),
            map(p.uv.max[0], p.uv.max[1]),
        ],
    }
}

fn quad_params(quad: VideoQuad, (kr, kb): (f32, f32), full_range: bool, alpha: f32) -> [f32; 12] {
    let origin = quad.uv[0];
    let du = [quad.uv[1][0] - origin[0], quad.uv[1][1] - origin[1]];
    let dv = [quad.uv[2][0] - origin[0], quad.uv[2][1] - origin[1]];
    let limited = if full_range { 0. } else { 1. };
    [
        origin[0], origin[1], du[0], du[1], dv[0], dv[1], 0.0, 0.0, kr, kb, limited, alpha,
    ]
}

struct Draw {
    target: Target,
    frame: Arc<Frame>,
    params: [f32; 12],
    tile: bool,
    prepared: Mutex<Option<(wgpu::RenderPipeline, Arc<Binding>)>>,
}

pub(super) fn coefficients(frame: &Frame) -> Result<(f32, f32), &'static str> {
    match frame.transfer {
        16 => return Err("Unsupported PQ transfer (16)"),
        18 => return Err("Unsupported HLG transfer (18)"),
        _ => {}
    }
    Ok(match frame.matrix {
        // Unspecified SD uses BT.601. Use BT.709 from 720 lines up.
        2 if frame.height < 720 => (0.299, 0.114),
        4 => (0.30, 0.11),
        5 | 6 => (0.299, 0.114),
        7 => (0.212, 0.087),
        8 => return Err("Unsupported YCgCo matrix (8)"),
        // Approximate BT.2020 constant luminance (10) with non-constant (9).
        9 | 10 => (0.2627, 0.0593),
        12 if frame.primaries == 9 => (0.2627, 0.0593),
        12 if frame.primaries == 12 => (0.22897, 0.07929),
        _ => (0.2126, 0.0722),
    })
}

impl Source {
    pub(super) fn surface_format(
        &self,
        resources: &egui_wgpu::CallbackResources,
    ) -> Option<wgpu::TextureFormat> {
        let format = resources.get::<wgpu::TextureFormat>().copied();
        if format.is_none() {
            self.stream
                .fail("Missing video surface format. Showing poster".into());
        }
        format
    }

    pub(super) fn paint(
        self: &Arc<Self>,
        ui: &egui::Ui,
        rect: egui::Rect,
        fit: Fit,
        alpha: f32,
        frame: Arc<Frame>,
        colour: (f32, f32),
    ) {
        let quad = video_quad(
            [frame.width as u32, frame.height as u32],
            0,
            [rect.width(), rect.height()],
            ui.ctx().pixels_per_point(),
            fit,
        );
        let dest = egui::Rect::from_min_max(
            rect.min + egui::Vec2::from(quad.min),
            rect.min + egui::Vec2::from(quad.max),
        );
        let params = quad_params(quad, colour, frame.full_range, alpha);
        ui.painter().add(egui_wgpu::Callback::new_paint_callback(
            dest,
            Draw {
                target: Target::Loop {
                    source: Arc::downgrade(self),
                    ctx: ui.ctx().clone(),
                },
                frame,
                params,
                tile: fit == Fit::Tile,
                prepared: Mutex::default(),
            },
        ));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_control(
    ui: &egui::Ui,
    rect: egui::Rect,
    fit: Fit,
    alpha: f32,
    frame: Arc<Frame>,
    display: [u32; 2],
    rotation: u8,
    colour: (f32, f32),
    textures: Arc<Cache>,
    visible: Arc<AtomicBool>,
    on_missing_format: Arc<dyn Fn() + Send + Sync>,
) {
    let quad = video_quad(
        display,
        rotation,
        [rect.width(), rect.height()],
        ui.ctx().pixels_per_point(),
        fit,
    );
    let dest = egui::Rect::from_min_max(
        rect.min + egui::Vec2::from(quad.min),
        rect.min + egui::Vec2::from(quad.max),
    );
    if dest.width() <= 0.0 || dest.height() <= 0.0 {
        return;
    }
    let params = quad_params(quad, colour, frame.full_range, alpha);
    ui.painter().add(egui_wgpu::Callback::new_paint_callback(
        dest,
        Draw {
            target: Target::Control {
                textures: Arc::downgrade(&textures),
                visible,
                on_missing_format,
            },
            frame,
            params,
            tile: fit == Fit::Tile,
            prepared: Mutex::default(),
        },
    ));
}

impl Planes {
    fn new(device: &Arc<wgpu::Device>, format: wgpu::TextureFormat, size: [u32; 2]) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("I420"),
            source: wgpu::ShaderSource::Wgsl(include_str!("i420.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("I420"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let textures = [1, 2, 2].map(|d| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video plane"),
                size: wgpu::Extent3d {
                    width: size[0].div_ceil(d),
                    height: size[1].div_ceil(d),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        });
        let views = textures
            .each_ref()
            .map(|t| t.create_view(&Default::default()));
        let samplers = [wgpu::AddressMode::ClampToEdge, wgpu::AddressMode::Repeat].map(|mode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: mode,
                address_mode_v: mode,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        });
        Self {
            views,
            samplers,
            bindings: Vec::new(),
            device: device.clone(),
            textures,
            uploaded: Weak::new(),
            pipeline,
            format,
        }
    }
    fn upload(&mut self, queue: &wgpu::Queue, frame: &Arc<Frame>) {
        let id = Arc::downgrade(frame);
        if self.uploaded.ptr_eq(&id) {
            return;
        }
        for (plane, bytes) in self.textures.iter().zip(&frame.planes) {
            queue.write_texture(
                plane.as_image_copy(),
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(plane.width()),
                    rows_per_image: None,
                },
                plane.size(),
            );
        }
        self.uploaded = id;
    }

    fn binding(&mut self, tile: bool) -> Arc<Binding> {
        // Concurrent draws can have different placement or opacity. A uniform
        // is reusable only when no prepared callback still references it.
        if let Some(b) = self
            .bindings
            .iter()
            .find(|b| b.tile == tile && Arc::strong_count(b) == 1)
        {
            return b.clone();
        }
        let views = &self.views;
        let sampler = &self.samplers[usize::from(tile)];
        let params = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video placement"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video planes"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&views[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&views[2]),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        let binding = Arc::new(Binding {
            tile,
            params,
            group,
        });
        self.bindings.push(binding.clone());
        binding
    }
}

enum EitherCache {
    Source(Arc<Source>),
    Control(Arc<Cache>),
}

impl EitherCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Planes>> {
        match self {
            Self::Source(source) => source.textures.0.lock().unwrap(),
            Self::Control(cache) => cache.0.lock().unwrap(),
        }
    }
}

impl egui_wgpu::CallbackTrait for Draw {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _: &egui_wgpu::ScreenDescriptor,
        _: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let (format, cache_arc, visible) = match &self.target {
            Target::Loop { source, ctx } => {
                let Some(source) = source.upgrade() else {
                    return vec![];
                };
                let Some(format) = source.surface_format(resources) else {
                    return vec![];
                };
                let s = source.stream.state.lock().unwrap();
                let visible = s.outputs.iter().any(|(c, v)| c == ctx && *v);
                drop(s);
                (format, EitherCache::Source(source), visible)
            }
            Target::Control {
                textures,
                visible,
                on_missing_format,
            } => {
                let Some(textures) = textures.upgrade() else {
                    return vec![];
                };
                let Some(format) = resources.get::<wgpu::TextureFormat>().copied() else {
                    on_missing_format();
                    return vec![];
                };
                (
                    format,
                    EitherCache::Control(textures),
                    visible.load(Ordering::Acquire),
                )
            }
        };
        // Layer renderers share the device Arc. A standalone renderer owns
        // its own callback resources, so give it a stable identity here.
        let device = resources
            .entry::<Arc<wgpu::Device>>()
            .or_insert_with(|| Arc::new(device.clone()));
        let size = [self.frame.width as u32, self.frame.height as u32];
        let mut cache = cache_arc.lock();
        let entry = cache
            .iter_mut()
            .find(|p| Arc::ptr_eq(&p.device, device) && p.format == format);
        // Only here do we know which device will actually paint this output.
        if !visible
            && !entry
                .as_ref()
                .is_some_and(|p| p.uploaded.ptr_eq(&Arc::downgrade(&self.frame)))
        {
            return vec![];
        }
        let planes = if let Some(p) = entry {
            if [p.textures[0].width(), p.textures[0].height()] != size {
                *p = Planes::new(device, format, size);
            }
            p
        } else {
            cache.push(Planes::new(device, format, size));
            cache.last_mut().unwrap()
        };
        planes.upload(queue, &self.frame);
        let binding = planes.binding(self.tile);
        queue.write_buffer(
            &binding.params,
            0,
            self.params.map(f32::to_ne_bytes).as_flattened(),
        );
        *self.prepared.lock().unwrap() = Some((planes.pipeline.clone(), binding));
        vec![]
    }
    fn paint(
        &self,
        _: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _: &egui_wgpu::CallbackResources,
    ) {
        if let Some((pipeline, group)) = &*self.prepared.lock().unwrap() {
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group.group, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

#[test]
fn hidden_devices_never_upload_and_formats_reuse_their_own_planes() {
    use egui_wgpu::CallbackTrait;
    use wgpu::TextureFormat::{Bgra8Unorm, Rgba8Unorm};

    let source = Arc::new(Source::default());
    let ctx = egui::Context::default();
    let frame = Arc::new(super::tests::picture(0, 16));
    let make_device = || {
        let (device, queue) = wgpu::Device::noop(&Default::default());
        (Arc::new(device), queue)
    };
    let a = make_device();
    let b = make_device();
    type Target = (Arc<wgpu::Device>, wgpu::Queue);
    let prepare = |(device, queue): &Target, format: wgpu::TextureFormat| {
        let draw = Draw {
            target: super::gpu::Target::Loop {
                source: Arc::downgrade(&source),
                ctx: ctx.clone(),
            },
            frame: frame.clone(),
            params: [0.; 12],
            tile: false,
            prepared: Mutex::default(),
        };
        let mut resources = egui_wgpu::CallbackResources::default();
        resources.insert(format);
        resources.insert(device.clone());
        draw.prepare(
            device,
            queue,
            &egui_wgpu::ScreenDescriptor {
                size_in_pixels: [2, 2],
                pixels_per_point: 1.,
            },
            &mut device.create_command_encoder(&Default::default()),
            &mut resources,
        );
        draw.prepared.into_inner().unwrap()
    };
    let visible = |v| source.stream.state.lock().unwrap().outputs = vec![(ctx.clone(), v)];
    visible(true);
    let (pipeline, first) = prepare(&a, Rgba8Unorm).unwrap();
    visible(false);
    assert!(prepare(&b, Rgba8Unorm).is_none());
    assert!(prepare(&a, Bgra8Unorm).is_none());
    assert_eq!(source.textures.0.lock().unwrap().len(), 1);
    let (_, concurrent) = prepare(&a, Rgba8Unorm).unwrap();
    assert_ne!(first.params, concurrent.params);
    let params = first.params.clone();
    drop(first);
    visible(true);
    assert!(prepare(&a, Bgra8Unorm).is_some());
    let (again, reused) = prepare(&a, Rgba8Unorm).unwrap();
    assert_eq!(pipeline, again);
    assert_eq!(params, reused.params);
    assert_eq!(source.textures.0.lock().unwrap().len(), 2);
}
