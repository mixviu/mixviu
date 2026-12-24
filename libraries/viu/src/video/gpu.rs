// SPDX-License-Identifier: MIT OR Apache-2.0
//! Keep native resolution planes per device. Placement, range and opacity
//! belong to the draw, so outputs with different fits share every upload.
use super::{Arc, Fit, Frame, Mutex, Weak};
use wgpu::util::DeviceExt;

#[derive(Default)]
pub(super) struct Cache(Arc<Mutex<Vec<Planes>>>);

struct Planes {
    device: wgpu::Device,
    textures: [wgpu::Texture; 3],
    uploaded: Weak<Frame>,
    pipeline: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
}

struct Draw {
    cache: Arc<Mutex<Vec<Planes>>>,
    frame: Arc<Frame>,
    params: [f32; 8],
    tile: bool,
    prepared: Mutex<Option<(wgpu::RenderPipeline, wgpu::BindGroup)>>,
}

impl Cache {
    pub fn contains(&self, frame: &Arc<Frame>) -> bool {
        let id = Arc::downgrade(frame);
        self.0
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.uploaded.ptr_eq(&id))
    }

    pub fn paint(&self, ui: &egui::Ui, rect: egui::Rect, fit: Fit, alpha: f32, frame: Arc<Frame>) {
        let p = crate::raster_fit::placement(
            [frame.width as u32, frame.height as u32],
            [rect.width(), rect.height()],
            ui.ctx().pixels_per_point(),
            fit,
        );
        let dest = egui::Rect::from_min_max(
            rect.min + egui::Vec2::from(p.min),
            rect.min + egui::Vec2::from(p.max),
        );
        let (kr, kb) = match frame.matrix {
            4 => (0.30, 0.11),
            5 | 6 => (0.299, 0.114),
            7 => (0.212, 0.087),
            9 => (0.2627, 0.0593),
            12 if frame.primaries == 9 => (0.2627, 0.0593),
            12 if frame.primaries == 12 => (0.22897, 0.07929),
            _ => (0.2126, 0.0722),
        };
        let limited = if frame.full_range { 0. } else { 1. };
        ui.painter().add(egui_wgpu::Callback::new_paint_callback(
            dest,
            Draw {
                cache: self.0.clone(),
                frame,
                params: [
                    p.uv.min[0],
                    p.uv.min[1],
                    p.uv.max[0],
                    p.uv.max[1],
                    kr,
                    kb,
                    limited,
                    alpha,
                ],
                tile: fit == Fit::Tile,
                prepared: Mutex::default(),
            },
        ));
    }
}

impl Planes {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, size: [u32; 2]) -> Self {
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
        Self {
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
        let Some(&format) = resources.get::<wgpu::TextureFormat>() else {
            return vec![];
        };
        let size = [self.frame.width as u32, self.frame.height as u32];
        let mut cache = self.cache.lock().unwrap();
        let planes = if let Some(p) = cache.iter_mut().find(|p| p.device == *device) {
            if [p.textures[0].width(), p.textures[0].height()] != size || p.format != format {
                *p = Planes::new(device, format, size);
            }
            p
        } else {
            cache.push(Planes::new(device, format, size));
            cache.last_mut().unwrap()
        };
        planes.upload(queue, &self.frame);
        let views = planes
            .textures
            .each_ref()
            .map(|t| t.create_view(&Default::default()));
        let mode = if self.tile {
            wgpu::AddressMode::Repeat
        } else {
            wgpu::AddressMode::ClampToEdge
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: mode,
            address_mode_v: mode,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("video placement"),
            contents: &self.params.map(f32::to_ne_bytes).concat(),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video planes"),
            layout: &planes.pipeline.get_bind_group_layout(0),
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
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        *self.prepared.lock().unwrap() = Some((planes.pipeline.clone(), group));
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
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}
