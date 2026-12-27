use crate::Picture;
use std::sync::Arc;
use wgpu::*;
use windows::{
    Win32::{Foundation::HWND, Graphics::DirectComposition::*},
    core::Interface,
};
use winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

pub struct Gpu {
    pub surface: Arc<Surface<'static>>,
    composition: IDCompositionDevice,
    _target: IDCompositionTarget,
    pub window: Arc<Window>,
    pub device: Device,
    queue: Queue,
    config: SurfaceConfiguration,
    pipeline: RenderPipeline,
    sampler: Sampler,
    vertices: Buffer,
    eye_source: Option<Texture>,
}
pub struct Tile {
    pub pts: i64,
    pub eye: i32,
    pub audio_origin: i64,
    group: BindGroup,
    pub mirror: bool,
    pub viewport: [u32; 2],
    pub bytes: u64,
    pub aspect: f32,
    pub angle: f32,
}

// Inverse-map the viewport into source space. Both rotated extents must fit.
pub fn crop(aspect: f32, angle: f32, cell: f32, x: f32, y: f32) -> [f32; 2] {
    let (s, c) = angle.to_radians().sin_cos();
    let scale = ((cell * c.abs() + s.abs()) / aspect).max(cell * s.abs() + c.abs());
    [
        0.5 + (x * cell * c - y * s) / (aspect * scale),
        0.5 + (x * cell * s + y * c) / scale,
    ]
}

// Adjacent cells share integer edges even when the display is not divisible by n.
pub fn cell_rect([w, h]: [u32; 2], n: usize, i: usize) -> ([u32; 2], [u32; 2]) {
    let edge = |extent: u32, k: usize| (extent * k as u32 + n as u32 / 2) / n as u32;
    let (col, row) = (i % n, i / n % n);
    let (x, y) = (edge(w, col), edge(h, row));
    (
        [x, y],
        [(edge(w, col + 1) - x).max(1), (edge(h, row + 1) - y).max(1)],
    )
}

#[test]
fn physical_cells() {
    let screen = [2560, 1600];
    assert_eq!(cell_rect(screen, 3, 0), ([0, 0], [853, 533]));
    assert_eq!(cell_rect(screen, 3, 4), ([853, 533], [854, 534]));
    assert_eq!(cell_rect(screen, 3, 8), ([1707, 1067], [853, 533]));
}

impl Gpu {
    pub fn new(window: Arc<Window>) -> Result<Self, Box<dyn std::error::Error>> {
        let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
            unreachable!()
        };
        let instance = Instance::new(&InstanceDescriptor {
            backends: Backends::DX12,
            ..Default::default()
        });
        // The target stays alive with the HWND. wgpu retains its own visual reference.
        let (composition, target, surface) = unsafe {
            let d: IDCompositionDevice = DCompositionCreateDevice(None)?;
            let t = d.CreateTargetForHwnd(HWND(handle.hwnd.get() as _), true)?;
            let visual = d.CreateVisual()?;
            t.SetRoot(&visual)?;
            let s = instance
                .create_surface_unsafe(SurfaceTargetUnsafe::CompositionVisual(visual.as_raw()))?;
            (d, t, s)
        };
        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            compatible_surface: Some(&surface),
            power_preference: PowerPreference::HighPerformance,
            ..Default::default()
        }))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
            required_features: if cfg!(feature = "bench") {
                adapter.features() & Features::TIMESTAMP_QUERY
            } else {
                Features::empty()
            },
            ..Default::default()
        }))?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width, size.height)
            .ok_or("DX12 surface unavailable")?;
        config.format = TextureFormat::Bgra8Unorm;
        config.alpha_mode = CompositeAlphaMode::PreMultiplied;
        config.present_mode = PresentMode::Fifo;
        config.desired_maximum_frame_latency = 1;
        if cfg!(feature = "bench") {
            eprintln!(
                "GPU={} {}x{} {:?}",
                adapter.get_info().name,
                size.width,
                size.height,
                config.present_mode
            );
        }
        surface.configure(&device, &config);
        unsafe { composition.Commit()? };
        let shader = device.create_shader_module(include_wgsl!("gallery.wgsl"));
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: None,
            cache: None,
            multiview: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[VertexBufferLayout {
                    array_stride: 32,
                    step_mode: VertexStepMode::Vertex,
                    attributes: &vertex_attr_array![0=>Float32x2,1=>Float32x2,2=>Float32x2,3=>Float32x2],
                }],
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(config.format.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
        });
        let sampler = device.create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let vertices = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 18 * 6 * 32,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(Self {
            surface: Arc::new(surface),
            composition,
            _target: target,
            window,
            device,
            queue,
            config,
            pipeline,
            sampler,
            vertices,
            eye_source: None,
        })
    }
    pub fn resize(&mut self, w: u32, h: u32) {
        if w > 0 && h > 0 && (w != self.config.width || h != self.config.height) {
            self.config.width = w;
            self.config.height = h;
            self.surface.configure(&self.device, &self.config);
            if let Err(e) = unsafe { self.composition.Commit() } {
                eprintln!("{e}");
            }
        }
    }
    pub fn viewport(&self, n: usize, i: usize) -> [u32; 2] {
        cell_rect([self.config.width, self.config.height], n, i).1
    }
    pub fn upload(&mut self, p: &Picture) -> Tile {
        let size = Extent3d {
            width: p.width,
            height: p.height,
            depth_or_array_layers: 1,
        };
        let format = if p.luma[0] > 0. {
            TextureFormat::R8Unorm
        } else {
            TextureFormat::Rgba8Unorm
        };
        // Queue writes are ordered after the previous projection submission.
        let texture = self
            .eye_source
            .take()
            .filter(|t| p.eye != 0 && t.size() == size && t.format() == format)
            .unwrap_or_else(|| {
                self.device.create_texture(&TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            });
        self.queue.write_texture(
            texture.as_image_copy(),
            p.bytes(),
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(p.stride()),
                rows_per_image: None,
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        let bind = |view: &TextureView| {
            self.device.create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: &self.pipeline.get_bind_group_layout(0),
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::TextureView(view),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(&self.sampler),
                    },
                ],
            })
        };
        let mut group = bind(&view);
        if p.eye != 0 {
            let [width, height] = p.target;
            let target = self
                .device
                .create_texture(&TextureDescriptor {
                    label: None,
                    size: Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: self.config.format,
                    usage: TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            let [x, y] = p.projection;
            let [kr, kb] = p.luma;
            let vertex = |u: f32, v: f32| {
                let [a, b] = if p.angle == 0. {
                    crop(
                        16. / 9.,
                        0.,
                        p.viewport[0] as f32 / p.viewport[1] as f32,
                        u - 0.5,
                        v - 0.5,
                    )
                } else {
                    [u, v]
                };
                [2. * u - 1., 1. - 2. * v, a, b, x, y, kr, kb]
            };
            let vertices = [vertex(0., 0.), vertex(2., 0.), vertex(0., 2.)];
            self.queue
                .write_buffer(&self.vertices, 0, bytemuck::cast_slice(&vertices));
            let mut encoder = self.device.create_command_encoder(&Default::default());
            #[cfg(feature = "bench")]
            let timer = self
                .device
                .features()
                .contains(Features::TIMESTAMP_QUERY)
                .then(|| {
                    self.device.create_query_set(&QuerySetDescriptor {
                        label: None,
                        ty: QueryType::Timestamp,
                        count: 2,
                    })
                });
            {
                let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                    #[cfg(feature = "bench")]
                    timestamp_writes: timer.as_ref().map(|query_set| RenderPassTimestampWrites {
                        query_set,
                        beginning_of_pass_write_index: Some(0),
                        end_of_pass_write_index: Some(1),
                    }),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: &target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations {
                            load: LoadOp::Clear(Color::BLACK),
                            store: StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                pass.set_pipeline(&self.pipeline);
                pass.set_vertex_buffer(0, self.vertices.slice(..));
                pass.set_bind_group(0, &group, &[]);
                pass.draw(0..3, 0..1);
            }
            #[cfg(feature = "bench")]
            let readback = timer.map(|timer| {
                let buffer = |usage| {
                    self.device.create_buffer(&BufferDescriptor {
                        label: None,
                        size: 16,
                        usage,
                        mapped_at_creation: false,
                    })
                };
                let resolve = buffer(BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC);
                let read = buffer(BufferUsages::MAP_READ | BufferUsages::COPY_DST);
                encoder.resolve_query_set(&timer, 0..2, &resolve, 0);
                encoder.copy_buffer_to_buffer(&resolve, 0, &read, 0, 16);
                read
            });
            self.queue.submit([encoder.finish()]);
            #[cfg(feature = "bench")]
            if let Some(read) = readback {
                let data = read.clone();
                let period = self.queue.get_timestamp_period();
                read.slice(..).map_async(MapMode::Read, move |result| {
                    if result.is_ok() {
                        let view = data.slice(..).get_mapped_range();
                        let times: &[u64] = bytemuck::cast_slice(&view);
                        eprintln!(
                            "projection_ns={}",
                            times[1].saturating_sub(times[0]) as f32 * period
                        );
                    }
                });
            }
            group = bind(&target);
            self.eye_source = Some(texture);
        }
        #[cfg(feature = "bench")]
        eprintln!(
            "tex={}x{} upload_bytes={} vr={}",
            p.target[0],
            p.target[1],
            p.bytes().len(),
            p.eye
        );
        Tile {
            pts: p.pts,
            eye: p.eye,
            audio_origin: p.audio_origin,
            group,
            mirror: p.mirror != 0,
            viewport: p.viewport,
            bytes: 4 * u64::from(p.target[0]) * u64::from(p.target[1]),
            aspect: if p.projection[0] > 0. {
                16. / 9.
            } else {
                p.aspect
            },
            angle: p.angle,
        }
    }
    pub fn draw<'a>(
        &mut self,
        n: usize,
        position: f32,
        tiles: impl Iterator<Item = (usize, &'a Tile)>,
    ) -> Result<(), SurfaceError> {
        let frame = self.surface.get_current_texture()?;
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut vertices = Vec::with_capacity(108);
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::TRANSPARENT),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.vertices.slice(..));
            let screen = [self.config.width, self.config.height];
            for (i, t) in tiles {
                let page = (i / (n * n)) as f32 - position;
                let ([left, top], [w, h]) = cell_rect(screen, n, i);
                let cell = w as f32 / h as f32;
                let aspect = if t.eye != 0 && t.angle == 0. {
                    t.viewport[0] as f32 / t.viewport[1] as f32
                } else {
                    t.aspect
                };
                let start = vertices.len() as u32;
                for (u, v) in [(0., 0.), (1., 0.), (0., 1.), (0., 1.), (1., 0.), (1., 1.)] {
                    let dx = if t.mirror { 0.5 - u } else { u - 0.5 };
                    let [s, b] = crop(aspect, t.angle, cell, dx, v - 0.5);
                    let x = (left as f32 + u * w as f32) / screen[0] as f32;
                    let y = (top as f32 + v * h as f32) / screen[1] as f32 + page;
                    vertices.push([2. * x - 1., 1. - 2. * y, s, b, 0., 0., 0., 0.]);
                }
                pass.set_bind_group(0, &t.group, &[]);
                pass.draw(start..start + 6, 0..1);
            }
        }
        if !vertices.is_empty() {
            self.queue
                .write_buffer(&self.vertices, 0, bytemuck::cast_slice(&vertices));
        }
        self.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        frame.present();
        Ok(())
    }
}
#[test]
fn centered_cover() {
    assert_eq!(crop(2., 0., 1., -0.5, 0.5), [0.25, 1.]);
    assert_eq!(crop(1., 0., 2., 0.5, 0.5), [1., 0.75]);
    let [u, v] = crop(2., 90., 1., 0.5, 0.5);
    assert!((u - 0.25).abs() < 1e-5 && (v - 1.).abs() < 1e-5);
}
