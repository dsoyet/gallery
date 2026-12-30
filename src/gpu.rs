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
    pub queue: Queue,
    pub memory: gallery::schedule::budget::Monitor,
    config: SurfaceConfiguration,
    renderer: Renderer,
}
pub use gallery::thumbnails::{Renderer, Tile, cell_rect};
impl Gpu {
    pub fn new(window: Arc<Window>) -> Result<Self, Box<dyn std::error::Error>> {
        let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
            unreachable!()
        };
        let instance = Instance::new(InstanceDescriptor {
            backends: Backends::DX12,
            ..InstanceDescriptor::new_without_display_handle()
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
        let renderer = Renderer::new(&device, &queue, config.format);
        let memory = gallery::schedule::budget::Monitor::new(&device);
        Ok(Self {
            memory,
            surface: Arc::new(surface),
            composition,
            _target: target,
            window,
            device,
            queue,
            config,
            renderer,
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
        self.renderer.upload(p)
    }
    pub fn draw<'a>(
        &mut self,
        n: usize,
        position: f32,
        tiles: impl Iterator<Item = (usize, &'a Tile)>,
    ) -> Result<(), CurrentSurfaceTexture> {
        let frame = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(frame) | CurrentSurfaceTexture::Suboptimal(frame) => {
                frame
            }
            status => return Err(status),
        };
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());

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
            self.renderer.draw(
                &mut pass,
                [self.config.width, self.config.height],
                n,
                position,
                tiles,
            );
        }
        self.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        self.queue.present(frame);
        Ok(())
    }
}
