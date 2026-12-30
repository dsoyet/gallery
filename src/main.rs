#[cfg(feature = "bench")]
mod bench;
mod gpu;
mod media;
use gallery::{Player, Projection, Start, State};
use gpu::{Gpu, Tile};
use media::{Event, Key, Picture};
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::{PhysicalPosition, PhysicalSize},
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    platform::windows::WindowAttributesExtWindows,
    window::{Fullscreen, Window, WindowId},
};

use gallery::schedule;
use schedule::{BATCH, PREVIEWS, Priority, plan};
const WORKERS: usize = 8;
fn parse_interval(arg: Option<&str>) -> Result<Duration, &'static str> {
    arg.and_then(|v| v.parse().ok())
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .filter(|d| !d.is_zero() && Instant::now().checked_add(*d).is_some())
        .ok_or("Expected a positive interval in seconds")
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "bench")]
    let clock = bench::Bench::new();
    let mut args = std::env::args_os().skip(1);
    let dir = std::path::PathBuf::from(
        args.next()
            .ok_or("Usage: gallery DIRECTORY [--grid 2x2|3x3] [--animated] [--interval seconds]")?,
    );
    if dir == std::path::Path::new("--clear-thumbnail-cache") && args.len() == 0 {
        return Ok(gallery::thumbnails::clear_cache()?);
    }
    if dir.to_string_lossy().replace('/', "\\").starts_with("\\\\") {
        return Err("Expected local directory".into());
    }
    let mut n = 2;
    let mut frames = 1;
    let mut interval = Duration::from_secs(3);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--grid") => {
                n = match args.next().as_deref().and_then(|x| x.to_str()) {
                    Some("3x3") => 3,
                    Some("2x2") => 2,
                    _ => return Err("Invalid grid".into()),
                }
            }
            Some("--animated") => frames = PREVIEWS,
            Some("--interval") => {
                interval = parse_interval(args.next().as_deref().and_then(|v| v.to_str()))?
            }
            _ => return Err("Invalid argument".into()),
        }
    }
    let events = EventLoop::<Event>::with_user_event().build()?;
    let proxy = events.create_proxy();
    let mut app = App {
        dir,
        proxy,
        player: None,
        closing: false,
        files: Default::default(),
        shown: None,
        cycles: option("PLAY_CYCLES").max(1),
        n,
        frames,
        gpu: None,
        count: 0,
        position: 0.,
        backward: false,
        mouse: None,
        preview: None,
        drag: None,
        pending: Default::default(),
        tx: None,
        busy: HashSet::new(),
        cache: HashMap::new(),
        budget: schedule::budget::Budget::new(2 << 30),
        retiring: Arc::default(),
        failed: HashSet::new(),
        tick: 0,
        interval,
        next: None,
        preview_page: 0,
        #[cfg(feature = "bench")]
        clock,
    };
    events.run_app(&mut app)?;
    gallery::thumbnails::finish_cache();
    if app.count == 0 || app.gpu.is_none() {
        std::process::exit(1)
    }
    Ok(())
}

struct App {
    dir: std::path::PathBuf,
    proxy: winit::event_loop::EventLoopProxy<Event>,
    player: Option<Player>,
    closing: bool,
    files: Arc<Vec<std::path::PathBuf>>,
    shown: Option<Key>,
    cycles: i32,
    n: usize,
    frames: usize,
    gpu: Option<Gpu>,
    count: usize,
    position: f32,
    backward: bool,
    mouse: Option<PhysicalPosition<f64>>,
    drag: Option<Press>,
    preview: Option<usize>,
    pending: std::collections::VecDeque<(Key, Option<Picture>)>,
    tx: Option<mpsc::Sender<media::Job>>,
    busy: HashSet<Key>,
    cache: HashMap<Key, Tile>,
    budget: schedule::budget::Budget,
    retiring: Arc<AtomicU64>,
    failed: HashSet<Key>,
    tick: usize,
    interval: Duration,
    next: Option<Instant>,
    preview_page: usize,
    #[cfg(feature = "bench")]
    clock: bench::Bench,
}
struct Press {
    origin: PhysicalPosition<f64>,
    page: f32,
    target: Option<usize>,
    moved: bool,
}
impl Press {
    fn update(&mut self, pos: PhysicalPosition<f64>, scale: f64) -> bool {
        self.moved |= (pos.x - self.origin.x).hypot(pos.y - self.origin.y) >= 5.0 * scale;
        self.moved
    }
}
fn cell_at(
    pos: PhysicalPosition<f64>,
    size: PhysicalSize<u32>,
    n: usize,
    page: usize,
) -> Option<usize> {
    if !(0.0..size.width as f64).contains(&pos.x) || !(0.0..size.height as f64).contains(&pos.y) {
        return None;
    }
    let col = (pos.x * n as f64 / size.width as f64) as usize;
    let row = (pos.y * n as f64 / size.height as f64) as usize;
    Some(page * n * n + row * n + col)
}
fn keep((i, frame): Key, size: usize, page: usize, preview_page: usize) -> bool {
    let owner = i / size;
    owner.abs_diff(page) <= 1 && (frame == 0 || owner == preview_page)
}
fn option(name: &str) -> i32 {
    if cfg!(feature = "bench") {
        std::env::var(name)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_default()
    } else {
        0
    }
}
impl App {
    fn trim(&mut self, priority: Priority) -> bool {
        let Some(gpu) = &self.gpu else { return true };
        let page = self.position.round() as usize;
        let size = self.n * self.n;
        let visible = page * size..(page + 1) * size;
        let resident = self.cache.values().map(|t| t.bytes).sum::<u64>();
        let retiring = self.retiring.load(Ordering::Relaxed);
        let inflight = gallery::thumbnails::staging_bytes()
            + self
                .pending
                .iter()
                .filter_map(|(_, p)| p.as_ref())
                .map(Picture::upload_bytes)
                .sum::<u64>();
        let memory = gpu.memory.latest();
        // Leave room for swapchain buffers, the projection pass and D3D12VA.
        let target = self.budget.update(
            Instant::now(),
            memory.pressure(resident, inflight, retiring, 768 << 20),
        );
        let limit = target.saturating_sub(retiring + inflight);
        let mut removed = 0;
        let mut retired = Vec::new();
        if resident > limit {
            let mut candidates: Vec<_> = self
                .cache
                .keys()
                .copied()
                .filter(|&key| priority.rank(&visible, key) > 2)
                .collect();
            candidates.sort_unstable_by_key(|&key| {
                (priority.rank(&visible, key), (key.0 / size).abs_diff(page))
            });
            for (index, slot) in candidates.into_iter().rev() {
                let first = schedule::batch_start(slot);
                for f in first..first + schedule::batch_len(first, self.frames) {
                    if let Some(tile) = self.cache.remove(&(index, f)) {
                        removed += tile.bytes;
                        retired.push(tile);
                    }
                }
                if resident - removed <= limit || removed >= 32 << 20 {
                    break;
                }
            }
            if removed != 0 {
                self.retire(retired);
                gpu.window.request_redraw();
            }
        }
        #[cfg(feature = "bench")]
        {
            let (local, used) = memory.local.unwrap_or_default();
            let (nonlocal, shared) = memory.nonlocal.unwrap_or_default();
            eprintln!(
                "l1 resident={resident} inflight={inflight} retiring={retiring} evicted={removed} budget={target} local={local} used={used} nonlocal={nonlocal} shared={shared} available={} reason={}",
                memory.available,
                self.budget.reason()
            );
        }
        let covers = self
            .cache
            .iter()
            .filter(|((_, slot), _)| *slot == 0)
            .map(|((i, _), t)| (t.bytes, visible.contains(i)));
        resident > limit || schedule::pressure(covers, self.frames, limit)
    }

    fn retire(&self, tiles: Vec<Tile>) {
        let counter = self.retiring.clone();
        counter.fetch_add(tiles.iter().map(|t| t.bytes).sum(), Ordering::Relaxed);
        gallery::thumbnails::retire(&self.gpu.as_ref().unwrap().queue, tiles, counter);
    }
    fn space(&mut self) {
        if let Some(p) = &self.player {
            p.set_paused(p.state() != State::Paused);
            return;
        }
        let Some(key) = self.shown else { return };
        let Some(t) = self.cache.get(&key) else {
            return;
        };
        let g = self.gpu.as_ref().unwrap();
        let proxy = self.proxy.clone();
        let start = Start::Frame {
            pts: t.pts,
            audio_origin_us: (t.audio_origin != i64::MIN).then_some(t.audio_origin),
        };
        match Player::open(
            &self.files[key.0],
            start,
            Projection::Auto,
            &g.device,
            &g.queue,
            g.surface.clone(),
            move |state| {
                if let State::Failed(code) = state {
                    eprintln!("Playback failed ({code})");
                }
                let _ = proxy.send_event(Event::Stopped);
            },
        ) {
            Ok(p) => {
                self.player = Some(p);
                self.tick = key.1;
                self.next = None;
            }
            Err(e) => eprintln!("Playback failed ({e})"),
        }
    }
    fn close(&mut self, el: &ActiveEventLoop) {
        if let Some(p) = &self.player {
            self.closing = true;
            p.stop()
        } else {
            el.exit()
        }
    }
    fn schedule(&mut self) {
        if self.player.is_some() {
            return;
        }
        let size = self.n * self.n;
        let page = self.position.round() as usize;
        let priority = Priority::new(self.tick, self.frames, self.backward);
        let pressure = self.trim(priority);
        let Some(tx) = &self.tx else { return };
        let Some(gpu) = &self.gpu else { return };
        let n = if self.preview.is_some() { 1 } else { self.n };
        let mut jobs = plan(self.position, size, self.count, self.frames);
        priority.order(
            &mut jobs,
            page * size..(page + 1) * size,
            pressure || self.preview.is_some(),
        );
        for k in jobs {
            if self.busy.len() >= WORKERS {
                break;
            }
            if self.preview.is_some_and(|i| i != k.0) {
                continue;
            }
            if k.1 != 0 && !self.cache.contains_key(&(k.0, 0)) {
                continue;
            }
            let viewport = gpu.viewport(n, k.0);
            if !self.failed.contains(&k)
                && !self.failed.contains(&(k.0, 0))
                && !self
                    .cache
                    .get(&k)
                    .is_some_and(|t| t.viewport[0] >= viewport[0] && t.viewport[1] >= viewport[1])
                && self.busy.insert(k)
            {
                let _ = tx.send((k, viewport));
            }
        }
    }
    fn navigate(&mut self, pos: f32) {
        let max = self.count.saturating_sub(1) / (self.n * self.n);
        let pos = pos.clamp(0., max as f32);
        if self.position != pos {
            self.backward = pos < self.position;
            self.position = pos;
            if pos.fract() == 0. && self.preview_page != pos as usize {
                self.preview_page = pos as usize;
                self.tick = 0;
                self.next = None;
            }
            self.schedule();
            if let Some(g) = &self.gpu {
                g.window.request_redraw()
            }
        }
    }
    fn turn(&mut self, by: f32) {
        if self.preview.is_some() {
            return;
        }
        self.drag = None;
        self.navigate(self.position.round() + by)
    }
    fn set_preview(&mut self, index: Option<usize>) {
        self.shown = None;
        self.preview = index;
        self.schedule();
        if let Some(g) = &self.gpu {
            g.window.request_redraw()
        }
    }
    fn redraw(&mut self, el: &ActiveEventLoop) {
        if self.player.is_some() {
            return;
        }
        // Keep a worker slot reserved until its last upload to bound staging memory.
        let limit = if self.position.fract() != 0. || self.drag.is_some() {
            1
        } else {
            4
        };
        let size = self.n * self.n;
        let page = self.position.round() as usize;
        let mut uploads = 0;
        let mut uploaded = 0;
        let mut replaced = Vec::new();
        let had_results = !self.pending.is_empty();
        while uploads < limit && uploaded < 8 << 20 {
            let Some((k, result)) = self.pending.pop_front() else {
                break;
            };
            if k.1 == 0 {
                self.busy.remove(&k);
            } else if k.1.is_multiple_of(BATCH) || k.1 + 1 == self.frames {
                self.busy.remove(&(k.0, schedule::batch_start(k.1)));
            }
            if !keep(k, size, page, self.preview_page) {
                continue;
            }
            if let Some(p) = result {
                if let Some(g) = &mut self.gpu {
                    #[cfg(feature = "bench")]
                    let start = Instant::now();
                    if self.cache.get(&k).is_some_and(|t| t.pts != p.pts) {
                        self.failed.insert(k);
                        continue;
                    }
                    #[cfg(feature = "bench")]
                    eprintln!("tile index={} sample={} pts={}", k.0, k.1, p.pts);
                    uploaded += p.upload_bytes();
                    if let Some(old) = self.cache.insert(k, g.upload(&p)) {
                        replaced.push(old);
                    }
                    uploads += 1;
                    #[cfg(feature = "bench")]
                    self.clock.record(p.times, start.elapsed());
                }
            } else {
                self.failed.insert(k);
            }
        }
        if !replaced.is_empty() {
            self.retire(replaced);
        }
        if had_results {
            self.schedule();
        }
        let Some(g) = &mut self.gpu else { return };
        if !self.pending.is_empty() {
            g.window.request_redraw()
        }
        // Change only the draw range. The grid position, cache keys and clock stay intact.
        let (first, end, n, position) = match self.preview {
            Some(i) => (i, i + 1, 1, 0.),
            None => (
                self.position.floor() as usize * size,
                ((self.position.ceil() as usize + 1) * size).min(self.count),
                self.n,
                self.position,
            ),
        };
        if self.frames > 1
            && self.next.is_none()
            && (first..end).any(|i| self.cache.contains_key(&(i, 0)))
        {
            self.next = Instant::now().checked_add(self.interval);
        }
        let tiles = (first..end).filter_map(|i| {
            self.cache
                .get(&(i, self.tick))
                .or_else(|| self.cache.get(&(i, 0)))
                .map(|t| (if self.preview.is_some() { 0 } else { i }, t))
        });
        match g.draw(n, position, tiles) {
            Ok(()) => {
                self.shown = self.preview.map(|i| {
                    if self.cache.contains_key(&(i, self.tick)) {
                        (i, self.tick)
                    } else {
                        (i, 0)
                    }
                });
                #[cfg(feature = "bench")]
                self.measure(el, first, end);
            }
            Err(wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated) => {
                let s = g.window.inner_size();
                g.resize(s.width, s.height);
                g.window.request_redraw();
                self.schedule();
            }
            Err(wgpu::CurrentSurfaceTexture::Timeout) => {
                g.window.request_redraw();
            }
            Err(wgpu::CurrentSurfaceTexture::Occluded) => {}
            Err(e) => {
                eprintln!("Surface acquisition failed: {e:?}");
                el.exit();
            }
        }
    }
}
impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let mut cursor = windows::Win32::Foundation::POINT::default();
        let monitor = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor) }
            .ok()
            .and_then(|_| {
                el.available_monitors().find(|monitor| {
                    let origin = monitor.position();
                    let size = monitor.size();
                    ((cursor.x - origin.x) as u32) < size.width
                        && ((cursor.y - origin.y) as u32) < size.height
                })
            });
        let attrs = Window::default_attributes()
            .with_decorations(false)
            .with_transparent(true)
            .with_no_redirection_bitmap(true)
            .with_fullscreen(Some(Fullscreen::Borderless(monitor)));
        match el.create_window(attrs).map_err(Into::into).and_then(|w| {
            // Overlap sparse extraction with D3D device creation.
            let size = w.inner_size();
            media::scan(
                std::mem::take(&mut self.dir),
                self.n,
                self.frames,
                [size.width, size.height],
                self.proxy.clone(),
            );
            Gpu::new(Arc::new(w))
        }) {
            Ok(g) => self.gpu = Some(g),
            Err(e) => {
                eprintln!("{e}");
                el.exit()
            }
        }
    }
    fn user_event(&mut self, el: &ActiveEventLoop, event: Event) {
        match event {
            #[cfg(feature = "bench")]
            Event::Finish => el.exit(),
            Event::Stopped => {
                self.player = None;
                if self.closing {
                    el.exit();
                    return;
                }
                if self.frames > 1 {
                    self.next = Instant::now().checked_add(self.interval);
                }
                self.schedule();
                if option("PLAY_FRAMES") != 0 {
                    self.cycles -= 1;
                }
                if let Some(g) = &mut self.gpu {
                    let s = g.window.inner_size();
                    g.resize(s.width, s.height);
                    g.window.request_redraw();
                }
            }
            Event::Files(files, tx) => {
                let count = files.len();
                self.files = files;
                self.count = count;
                if self.count == 0 {
                    eprintln!("No videos found");
                    el.exit();
                    return;
                }
                self.busy
                    .extend((0..count.min(self.n * self.n)).map(|i| (i, 0)));
                self.tx = Some(tx);
            }
            Event::Ready(k, result) => {
                if k.1 == 0 {
                    self.pending.push_front((k, result));
                } else {
                    self.pending.push_back((k, result));
                }
                if let Some(g) = &self.gpu {
                    g.window.request_redraw()
                }
                return;
            }
        }
        self.schedule();
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let now = Instant::now();
        if self.next.is_some_and(|next| now >= next) {
            self.tick = (self.tick + 1) % self.frames;
            self.schedule();
            self.next = now.checked_add(self.interval);
            if let Some(g) = &self.gpu {
                g.window.request_redraw()
            }
        }
        let deadline = self
            .player
            .as_ref()
            .and_then(|p| p.repeat(now))
            .or(self.next);
        el.set_control_flow(deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        #[cfg(feature = "bench")]
        self.drive(el);
    }
    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, e: WindowEvent) {
        let Some(g) = &mut self.gpu else { return };
        match e {
            WindowEvent::CloseRequested => self.close(el),
            WindowEvent::KeyboardInput { ref event, .. }
                if self.player.is_some()
                    && matches!(
                        event.physical_key,
                        PhysicalKey::Code(KeyCode::ArrowLeft | KeyCode::ArrowRight)
                    ) =>
            {
                if !event.repeat {
                    let dir = if event.physical_key == PhysicalKey::Code(KeyCode::ArrowRight) {
                        1
                    } else {
                        -1
                    };
                    self.player
                        .as_ref()
                        .unwrap()
                        .hold(dir, event.state.is_pressed());
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::Escape) => self.close(el),
                    PhysicalKey::Code(KeyCode::Space)
                        if self.preview.is_some() && !event.repeat =>
                    {
                        self.space()
                    }
                    PhysicalKey::Code(KeyCode::KeyQ) if !event.repeat && self.player.is_some() => {
                        self.player.as_ref().unwrap().stop()
                    }
                    PhysicalKey::Code(KeyCode::KeyQ) if !event.repeat && self.preview.is_some() => {
                        self.set_preview(None)
                    }
                    PhysicalKey::Code(KeyCode::PageUp | KeyCode::ArrowUp | KeyCode::ArrowLeft) => {
                        self.turn(-1.)
                    }
                    PhysicalKey::Code(
                        KeyCode::PageDown | KeyCode::ArrowDown | KeyCode::ArrowRight,
                    ) => self.turn(1.),
                    _ => {}
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state,
                ..
            } if self.player.is_some() => {
                self.player
                    .as_ref()
                    .unwrap()
                    .drag(state == ElementState::Pressed);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(p) = &self.player {
                    let steps = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y,
                        MouseScrollDelta::PixelDelta(pos) => pos.y as f32 / 120.,
                    };
                    p.motion(0., 0., steps);
                    return;
                }
                let y = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32,
                };
                if y != 0. {
                    self.turn(-y.signum())
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let last = self.mouse.replace(position);
                if let Some(p) = &self.player {
                    if let Some(old) = last {
                        let scale = g.window.scale_factor();
                        p.motion(
                            ((position.x - old.x) / scale) as f32,
                            ((position.y - old.y) / scale) as f32,
                            0.,
                        );
                    }
                    return;
                }
                if let Some(press) = &mut self.drag
                    && press.update(position, g.window.scale_factor())
                {
                    let h = g.window.inner_size().height.max(1);
                    let page = press.page + (press.origin.y - position.y) as f32 / h as f32;
                    self.navigate(page)
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.mouse = None;
                if let Some(press) = &mut self.drag {
                    press.moved = true;
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state: ElementState::Pressed,
                ..
            } if self.preview.is_none() => {
                // A stationary pointer may not have sent CursorMoved since launch.
                if self.mouse.is_none() {
                    let mut cursor = windows::Win32::Foundation::POINT::default();
                    if let Ok(offset) = g.window.inner_position()
                        && unsafe {
                            windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor)
                        }
                        .is_ok()
                    {
                        self.mouse = Some(PhysicalPosition::new(
                            (cursor.x - offset.x) as f64,
                            (cursor.y - offset.y) as f64,
                        ));
                    }
                }
                let Some(origin) = self.mouse else { return };
                let target = cell_at(
                    origin,
                    g.window.inner_size(),
                    self.n,
                    self.position as usize,
                )
                .filter(|&i| self.cache.contains_key(&(i, 0)));
                self.drag = Some(Press {
                    origin,
                    page: self.position,
                    target,
                    moved: false,
                });
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state: ElementState::Released,
                ..
            } => {
                let Some(press) = self.drag.take() else {
                    return;
                };
                if press.moved {
                    self.turn(0.);
                } else if let Some(i) = press.target
                    && self.mouse.and_then(|pos| {
                        cell_at(pos, g.window.inner_size(), self.n, press.page as usize)
                    }) == Some(i)
                {
                    self.set_preview(Some(i));
                }
            }
            WindowEvent::Focused(false) => {
                if let Some(p) = &self.player {
                    p.drag(false);
                    p.hold(0, false);
                }
                if self.drag.take().is_some() {
                    self.turn(0.)
                }
            }
            WindowEvent::Resized(_) if self.player.is_some() => {
                self.player.as_ref().unwrap().stop()
            }
            WindowEvent::Resized(s) => {
                g.resize(s.width, s.height);
                g.window.request_redraw();
                self.schedule()
            }
            WindowEvent::RedrawRequested => self.redraw(el),
            _ => {}
        }
    }
}
#[test]
fn click_and_drag() {
    let size = PhysicalSize::new(2560, 1600);
    let pos = PhysicalPosition::new;
    assert_eq!(cell_at(pos(1280., 800.), size, 2, 1), Some(7));
    assert_eq!(cell_at(pos(2559., 1599.), size, 3, 2), Some(26));
    assert_eq!(cell_at(pos(2560., 0.), size, 3, 0), None);
    assert_eq!(cell_at(pos(-1., 500.), size, 2, 0), None);
    let mut press = Press {
        origin: pos(10., 10.),
        page: 0.,
        target: Some(0),
        moved: false,
    };
    assert!(!press.update(pos(12., 11.), 1.));
    assert!(press.update(pos(30., 10.), 1.));
    assert!(press.update(pos(10., 10.), 1.));
}
#[test]
fn bounded_and_current() {
    let keys = plan(100.5, 9, 10000, PREVIEWS);
    assert_eq!(keys.len(), 18);
    assert!(keys.iter().all(|&(i, _)| (900..918).contains(&i)));
    assert_eq!(plan(1., 4, 5, 1), [(4, 0), (0, 0), (1, 0), (2, 0), (3, 0)]);
    let jobs = plan(1., 9, 10000, PREVIEWS);
    assert_eq!(jobs.len(), 54);
    // At most three pages of covers and one page of extra samples.
    let resident = (0..10000)
        .flat_map(|i| (0..PREVIEWS).map(move |f| (i, f)))
        .filter(|&key| keep(key, 9, 101, 100))
        .count();
    assert_eq!(resident, 108);
    assert!(!keep((900, 3), 9, 101, 101));
    assert!(keep((900, 0), 9, 101, 101));
    for i in 9..18 {
        let samples: Vec<_> = jobs
            .iter()
            .filter(|k| k.0 == i)
            .flat_map(|&(_, start)| start..start + if start == 0 { 1 } else { BATCH })
            .collect();
        assert_eq!(samples, (0..10).collect::<Vec<_>>());
    }
}
#[test]
fn interval_seconds() {
    assert_eq!(parse_interval(Some("0.25")), Ok(Duration::from_millis(250)));
    for bad in [
        None,
        Some("0"),
        Some("-1"),
        Some("NaN"),
        Some("inf"),
        Some("1e40"),
        Some("abc"),
    ] {
        assert!(parse_interval(bad).is_err());
    }
}
