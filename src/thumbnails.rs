#[path = "readback.rs"]
mod readback;
pub use readback::{drain_readbacks, persist_texture, staging_bytes};
#[cfg(windows)]
#[path = "windows_cache.rs"]
mod windows_cache;
#[cfg(windows)]
pub(crate) use windows_cache::playing;
#[cfg(windows)]
pub use windows_cache::{Image, Save, cache, clear_cache, finish_cache, image};

#[cfg(windows)]
use std::ffi::{CString, c_char};
use wgpu::*;
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
pub struct Decoded {
    pixels: *mut u8,
    width: u32,
    height: u32,
    pub aspect: f32,
    pub angle: f32,
    pub times: [i64; 3],
    pub mirror: i32,
    pub projection: [f32; 2],
    pub pts: i64,
    pub eye: i32,
    pub audio_origin: i64,
    pub viewport: [u32; 2],
    pub target: [u32; 2],
    luma: [f32; 2],
}
// The FFmpeg allocation has a single owner and no references back into the decoder.
#[cfg(windows)]
unsafe impl Send for Decoded {}
#[cfg(windows)]
pub struct Picture {
    frame: Decoded,
    restored: Option<Vec<u8>>,
    save: std::cell::Cell<Option<Save>>,
    pub video: bool,
}
#[cfg(windows)]
impl std::ops::Deref for Picture {
    type Target = Decoded;
    fn deref(&self) -> &Decoded {
        &self.frame
    }
}
#[cfg(windows)]
impl Picture {
    fn stride(&self) -> u32 {
        self.width * if self.luma[0] > 0. { 1 } else { 4 }
    }
    pub fn upload_bytes(&self) -> u64 {
        u64::from(self.stride()) * u64::from(self.height)
    }
    fn bytes(&self) -> &[u8] {
        if let Some(pixels) = &self.restored {
            return pixels;
        }
        unsafe {
            std::slice::from_raw_parts(self.pixels, self.stride() as usize * self.height as usize)
        }
    }
}
#[cfg(windows)]
impl Drop for Decoded {
    fn drop(&mut self) {
        unsafe { release_pixels(self.pixels) }
    }
}
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
#[unsafe(no_mangle)]
unsafe extern "C" fn gallery_cancelled(flag: *const AtomicBool) -> i32 {
    // extract is synchronous, including the AVIO interrupt handler.
    unsafe { (*flag).load(Ordering::Relaxed) as i32 }
}
/// Classify a lowercase suffix without doing IO.
pub fn video_extension(ext: &str) -> bool {
    const VIDEO: &str = "mp4 m4v mov qt mkv webm avi divx flv f4v mpg mpeg mpeg2 mpe m2v m1v vob vro ts mts m2ts m2t trp wmv asf 3gp 3g2 3gpp ogv ogm ogg rm rmvb mxf dv h264 264 avc hevc h265 265 av1 ivf y4m nut nsv wtv dvr-ms mjpeg mjpg amv mod tod bink bik smk gxf mxg";
    VIDEO.split_ascii_whitespace().any(|e| e == ext)
}
#[cfg(windows)]
/// Probe at most 8 KiB for a video container on a worker.
pub fn video_header(path: &std::path::Path) -> bool {
    CString::new(format!("file:{}", path.display()))
        .is_ok_and(|name| unsafe { probe(name.as_ptr()) != 0 })
}
#[cfg(windows)]
unsafe extern "C" {
    #[link_name = "video_header"]
    fn probe(path: *const c_char) -> i32;

    fn extract(
        path: *const c_char,
        sample: i32,
        count: i32,
        frames: i32,
        width: u32,
        height: u32,
        out: *mut Decoded,
        cancel: *const AtomicBool,
    ) -> i32;
    fn release_pixels(p: *mut u8);
}

#[cfg(windows)]
/// Decode a bounded batch on a caller-owned worker. Drop obsolete results between batches.
pub fn sample(
    path: &std::path::Path,
    start: usize,
    frames: usize,
    [w, h]: [u32; 2],
    cancel: Option<&AtomicBool>,
) -> Vec<Option<Picture>> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed))
        || start >= frames
        || frames > crate::schedule::PREVIEWS
        || w == 0
        || h == 0
        || w > 16384
        || h > 16384
    {
        return vec![];
    }
    let count = crate::schedule::batch_len(start, frames);
    let Ok(name) = CString::new(format!("file:{}", path.display())) else {
        return vec![];
    };
    // Keep sparse extraction batched, but never decode through a valid restored slot.
    let mut slots = Vec::with_capacity(count);
    for slot in start..start + count {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return vec![];
        }
        slots.push(windows_cache::lookup(path, slot, frames, [w, h], true));
    }
    let mut pictures = Vec::with_capacity(count);
    let mut slots = slots.into_iter().peekable();
    while let Some(slot) = slots.next() {
        let mut saves = match slot {
            Image::Hit(p) => {
                pictures.push(Some(p));
                continue;
            }
            Image::Miss(save) => vec![save],
        };
        while let Some(Image::Miss(save)) = slots.next_if(|s| matches!(s, Image::Miss(_))) {
            saves.push(save);
        }
        let mut out: [Decoded; crate::schedule::BATCH] = Default::default();
        let decoded = unsafe {
            extract(
                name.as_ptr(),
                (start + pictures.len()) as _,
                saves.len() as _,
                frames as _,
                w,
                h,
                out.as_mut_ptr(),
                cancel.map_or(std::ptr::null(), std::ptr::from_ref),
            )
        };
        #[cfg(feature = "bench")]
        eprintln!("l2 extract=1 decoded={decoded}");
        let _ = decoded;
        for (frame, save) in out.into_iter().zip(saves) {
            pictures.push((!frame.pixels.is_null()).then(|| Picture::decoded(frame, save)));
        }
    }
    pictures
}
#[cfg(target_os = "android")]
pub(crate) fn texture_bytes(texture: &Texture) -> u64 {
    use wgpu::hal::{api::Vulkan, vulkan::TextureMemory};
    // Borrow the HAL suballocation only while its texture guard is live.
    if let Some(raw) = unsafe { texture.as_hal::<Vulkan>() }
        && let TextureMemory::Allocation(allocation) = unsafe { raw.memory() }
    {
        return allocation.size();
    }
    // Dedicated or imported thumbnail without a wgpu allocation record.
    4 * u64::from(texture.width()) * u64::from(texture.height())
}

pub struct Tile {
    /// Share the existing thumbnail allocation with the native XR grid.
    #[cfg(target_os = "android")]
    pub view: TextureView,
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
use crate::crop;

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
    assert_eq!(cell_rect(screen, 4, 31), ([1920, 1200], [640, 400]));
}

pub struct Renderer {
    device: Device,
    queue: Queue,
    #[cfg(windows)]
    format: TextureFormat,
    pipeline: RenderPipeline,
    sampler: Sampler,
    vertices: Buffer,
    #[cfg(windows)]
    eye_source: Option<Texture>,
}
impl Renderer {
    pub fn new(device: &Device, queue: &Queue, format: TextureFormat) -> Self {
        let shader = device.create_shader_module(include_wgsl!("gallery.wgsl"));
        let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: None,
            cache: None,
            multiview_mask: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(VertexBufferLayout {
                    array_stride: 32,
                    step_mode: VertexStepMode::Vertex,
                    attributes: &vertex_attr_array![0=>Float32x2,1=>Float32x2,2=>Float32x2,3=>Float32x2],
                })],
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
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
            size: 2 * 16 * 6 * 32,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            device: device.clone(),
            queue: queue.clone(),
            #[cfg(windows)]
            format,
            pipeline,
            sampler,
            vertices,
            #[cfg(windows)]
            eye_source: None,
        }
    }
    /// Bind a host-rendered texture for the same grid pass as video.
    pub fn tile(&self, view: &TextureView, viewport: [u32; 2]) -> Tile {
        let group = self.device.create_bind_group(&BindGroupDescriptor {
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
        });
        Tile {
            #[cfg(target_os = "android")]
            view: view.clone(),
            group,
            viewport,
            pts: 0,
            audio_origin: i64::MIN,
            eye: 0,
            mirror: false,
            angle: 0.,
            aspect: viewport[0] as f32 / viewport[1] as f32,
            #[cfg(target_os = "android")]
            bytes: texture_bytes(view.texture()),
            #[cfg(not(target_os = "android"))]
            bytes: 4 * viewport[0] as u64 * viewport[1] as u64,
        }
    }
    #[cfg(windows)]
    pub fn upload(&mut self, p: &Picture) -> Tile {
        #[cfg(feature = "bench")]
        let at = std::time::Instant::now();
        let project = p.eye != 0 && p.restored.is_none();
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
        let texture = project
            .then(|| self.eye_source.take())
            .flatten()
            .filter(|t| t.size() == size && t.format() == format)
            .unwrap_or_else(|| {
                self.device.create_texture(&TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    texture_binding_view_dimension: None,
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
        if project {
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
                    texture_binding_view_dimension: None,
                    format: self.format,
                    usage: TextureUsages::TEXTURE_BINDING
                        | TextureUsages::RENDER_ATTACHMENT
                        | TextureUsages::COPY_SRC,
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
            if let Some(save) = p.save.take() {
                save.texture(self, p.metadata(), &target);
            }
            #[cfg(feature = "bench")]
            if let Some(read) = readback {
                let data = read.clone();
                let period = self.queue.get_timestamp_period();
                read.slice(..).map_async(MapMode::Read, move |result| {
                    if result.is_ok() {
                        let view = data.slice(..).get_mapped_range().unwrap();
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
        if p.restored.is_some() {
            eprintln!(
                "l2 upload_us={} bytes={} pts={} eye={}",
                at.elapsed().as_micros(),
                p.upload_bytes(),
                p.pts,
                p.eye
            );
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
        &self,
        pass: &mut RenderPass<'_>,
        screen: [u32; 2],
        n: usize,
        position: f32,
        tiles: impl Iterator<Item = (usize, &'a Tile)>,
    ) {
        let mut vertices = Vec::with_capacity(2 * n * n * 6);
        {
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.vertices.slice(..));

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
    }
}
#[test]
fn centered_cover() {
    assert_eq!(crop(2., 0., 1., -0.5, 0.5), [0.25, 1.]);
    assert_eq!(crop(1., 0., 2., 0.5, 0.5), [1., 0.75]);
    let [u, v] = crop(2., 90., 1., 0.5, 0.5);
    assert!((u - 0.25).abs() < 1e-5 && (v - 1.).abs() < 1e-5);
}

#[cfg(windows)]
#[test]
fn cancelled_batch_never_opens_input() {
    let stop = AtomicBool::new(true);
    assert!(
        sample(
            std::path::Path::new("unused"),
            1,
            10,
            [100, 100],
            Some(&stop)
        )
        .is_empty()
    );
}

/// Keep charged resident views alive until all submitted draws have finished.
/// The callback only hands off ownership. The worker destroys the bindings.
pub fn retire(
    queue: &Queue,
    tiles: Vec<Tile>,
    retiring: std::sync::Arc<std::sync::atomic::AtomicU64>,
) {
    use std::sync::{Arc, OnceLock, atomic::AtomicU64, mpsc};
    type Retired = (Vec<Tile>, Arc<AtomicU64>);
    static REAPER: OnceLock<mpsc::Sender<Retired>> = OnceLock::new();
    let tx = REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Retired>();
        std::thread::spawn(move || {
            for (tiles, counter) in rx {
                let bytes = tiles.iter().map(|t| t.bytes).sum::<u64>();
                drop(tiles);
                counter.fetch_sub(bytes, std::sync::atomic::Ordering::Relaxed);
            }
        });
        tx
    });
    queue.on_submitted_work_done(move || {
        let _ = tx.send((tiles, retiring));
    });
}
