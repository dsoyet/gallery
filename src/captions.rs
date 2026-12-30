//! GPU sidecar overlay. The video owner supplies the accepted frame PTS,
//! after rejecting superseded seeks. A session never owns a swapchain.
use crate::subtitles::{Line, Subtitles};
use glyphon::{
    Attrs, Buffer, Cache, Color, FontSystem, Metrics, Resolution, Shaping, Style, SwashCache,
    TextArea, TextAtlas, TextBounds, TextRenderer, Viewport, Weight,
    cosmic_text::{Align, UnderlineStyle},
};
use std::sync::mpsc;
use wgpu::{Device, Queue, TextureFormat};

pub struct Overlay {
    track: Subtitles,
    fonts: Option<mpsc::Receiver<FontSystem>>,
    gpu: Option<Glyphs>,
}

struct Glyphs {
    font: FontSystem,
    swash: SwashCache,
    viewport: Viewport,
    atlas: TextAtlas,
    renderer: TextRenderer,
    format: TextureFormat,
    size: [u32; 2],
    lines: Vec<Line>,
}

fn fonts() -> FontSystem {
    #[cfg(windows)]
    {
        let mut fonts = FontSystem::new();
        fonts.db_mut().set_sans_serif_family("Microsoft YaHei");
        fonts
    }
    #[cfg(target_os = "android")]
    {
        let mut db = glyphon::fontdb::Database::new();
        db.load_fonts_dir("/system/fonts");
        db.set_sans_serif_family("Noto Sans CJK SC");
        FontSystem::new_with_locale_and_db("zh-CN".into(), db)
    }
}

impl Overlay {
    pub fn new(track: Subtitles) -> Self {
        Self {
            track,
            fonts: None,
            gpu: None,
        }
    }

    /// None for gaps, otherwise whether a retained layer needs repainting.
    /// Never wait for font discovery, sidecar I/O or a decoding worker.
    pub fn prepare(
        &mut self,
        device: &Device,
        queue: &Queue,
        size: [u32; 2],
        format: TextureFormat,
        pts_us: i64,
        generation: u64,
    ) -> Option<bool> {
        // Only the accepted image is sampled. No pending seek target or
        // asynchronous cue result can replace it between draws.
        let lines = self.track.at(pts_us, generation);
        if self.gpu.is_none() {
            if self.fonts.is_none() {
                if !self.track.loaded() {
                    return None;
                }
                let (tx, rx) = mpsc::channel();
                self.fonts = Some(rx);
                let _ = std::thread::Builder::new().spawn(move || {
                    let _ = tx.send(fonts());
                });
                return None;
            }
            let font = self.fonts.as_ref()?.try_recv().ok()?;
            self.gpu = Some(Glyphs::new(device, queue, format, font));
        }
        let gpu = self.gpu.as_mut()?;
        if lines.is_empty() {
            return None;
        }
        if gpu.format != format {
            let old = self.gpu.take()?;
            self.gpu = Some(Glyphs::new(device, queue, format, old.font));
        }
        let gpu = self.gpu.as_mut()?;
        if gpu.size == size && gpu.lines == lines {
            return Some(false);
        }
        gpu.lines.clear();
        gpu.layout(device, queue, size, lines)?;
        gpu.size = size;
        gpu.lines.extend_from_slice(lines);
        #[cfg(all(windows, feature = "bench"))]
        eprintln!("caption pts_us={pts_us} lines={}", lines.len());
        Some(true)
    }

    /// Use only after prepare returns Some. Retained spatial layers need a
    /// transparent clear, while a Surface preserves the native video draw.
    pub fn draw(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, clear: bool) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Subtitles"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: if clear {
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                    } else {
                        wgpu::LoadOp::Load
                    },
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let _ = gpu.renderer.render(&gpu.atlas, &gpu.viewport, &mut pass);
    }

    pub fn composite(
        &mut self,
        device: &Device,
        queue: &Queue,
        texture: &wgpu::Texture,
        pts_us: i64,
        generation: u64,
    ) -> Option<bool> {
        let changed = self.prepare(
            device,
            queue,
            [texture.width(), texture.height()],
            texture.format(),
            pts_us,
            generation,
        )?;
        let mut encoder = device.create_command_encoder(&Default::default());
        self.draw(
            &mut encoder,
            &texture.create_view(&Default::default()),
            false,
        );
        queue.submit([encoder.finish()])?;
        Some(changed)
    }
}

impl Glyphs {
    fn new(device: &Device, queue: &Queue, format: TextureFormat, font: FontSystem) -> Self {
        let cache = Cache::new(device);
        let mut atlas =
            TextAtlas::with_color_mode(device, queue, &cache, format, glyphon::ColorMode::Web);
        let renderer = TextRenderer::new(&mut atlas, device, Default::default(), None);
        Self {
            font,
            swash: SwashCache::new(),
            viewport: Viewport::new(device, &cache),
            atlas,
            renderer,
            format,
            size: [0, 0],
            lines: Vec::new(),
        }
    }

    fn layout(
        &mut self,
        device: &Device,
        queue: &Queue,
        [width, height]: [u32; 2],
        lines: &[Line],
    ) -> Option<()> {
        self.viewport.update(queue, Resolution { width, height });
        let (w, h) = (width as f32, height as f32);
        let mut size = (w * 0.044).min(h * 0.054).max(12.);
        let mut buffer = Buffer::new(&mut self.font, Metrics::new(size, size * 1.25));
        buffer.set_size(Some(w * 0.90), None);
        buffer.set_rich_text(
            lines.iter().enumerate().flat_map(|(i, line)| {
                let mut a = Attrs::new();
                if line.bold {
                    a = a.weight(Weight::BOLD);
                }
                if line.italic {
                    a = a.style(Style::Italic);
                }
                if line.underline {
                    a = a.underline(UnderlineStyle::Single);
                }
                [
                    (if i == 0 { "" } else { "\n" }, Attrs::new()),
                    (line.text.as_str(), a),
                ]
            }),
            &Attrs::new(),
            Shaping::Advanced,
            Some(Align::Center),
        );
        let block = loop {
            buffer.shape_until_scroll(&mut self.font, false);
            let block = buffer
                .layout_runs()
                .map(|r| r.line_top + r.line_height)
                .last()?;
            if block <= h * 0.42 || size <= 12. {
                break block;
            }
            size = (size * 0.8).max(12.);
            buffer.set_metrics(Metrics::new(size, size * 1.25));
        };
        let radius = (size / 22.).round().max(1.);
        let top = (h * 0.92 - block).max(h * 0.05);
        self.atlas.trim();
        self.renderer
            .prepare(
                device,
                queue,
                &mut self.font,
                &mut self.atlas,
                &self.viewport,
                [
                    (-1, -1),
                    (0, -1),
                    (1, -1),
                    (-1, 0),
                    (1, 0),
                    (-1, 1),
                    (0, 1),
                    (1, 1),
                    (0, 0),
                ]
                .into_iter()
                .map(|(x, y)| TextArea {
                    buffer: &buffer,
                    left: w * 0.05 + x as f32 * radius,
                    top: top + y as f32 * radius,
                    scale: 1.,
                    bounds: TextBounds {
                        left: 0,
                        top: 0,
                        right: width as i32,
                        bottom: height as i32,
                    },
                    default_color: if (x, y) == (0, 0) {
                        Color::rgb(255, 255, 255)
                    } else {
                        Color::rgb(0, 0, 0)
                    },
                    custom_glyphs: &[],
                }),
                &mut self.swash,
            )
            .ok()
    }
}
