//! Windows DX12 playback, Android shared-device playback and portable Grid rendering.
#[cfg(all(target_os = "android", feature = "android"))]
pub mod android;
pub mod captions;
#[cfg(feature = "thumbnails")]
pub mod disk;
#[cfg(any(test, all(target_os = "android", feature = "android")))]
#[path = "android/seek.rs"]
mod quest_seek;
#[cfg(feature = "thumbnails")]
pub mod schedule;
pub mod subtitles;
#[cfg(feature = "thumbnails")]
pub mod thumbnails;
#[cfg(windows)]
use std::{
    ffi::{CString, c_char, c_void},
    path::Path,
};
use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(windows)]
use wgpu::CurrentSurfaceTexture;
#[cfg(windows)]
use windows::core::Interface;

/// Coordinates for a centered, rotated cover crop. Input offsets are relative to the cell center.
pub fn crop(aspect: f32, angle: f32, cell: f32, x: f32, y: f32) -> [f32; 2] {
    let (s, c) = angle.to_radians().sin_cos();
    let scale = ((cell * c.abs() + s.abs()) / aspect).max(cell * s.abs() + c.abs());
    [
        0.5 + (x * cell * c - y * s) / (aspect * scale),
        0.5 + (x * cell * s + y * c) / scale,
    ]
}

#[derive(Clone, Copy)]
pub enum Projection {
    Auto,
    Flat,
    Vr180Left,
    Vr180Right,
}

pub enum Start {
    /// Relative to the beginning of the video, with microsecond precision.
    At(Duration),
    /// Exact best-effort video timestamp in stream ticks. Optional absolute
    /// audio origin in microseconds enables parallel audio initialization.
    Frame {
        pts: i64,
        audio_origin_us: Option<i64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Playing,
    Paused,
    Stopping,
    Ended,
    Stopped,
    Failed(i32),
}

/// Dropping this handle requests cancellation. Completion is asynchronous.
pub struct Player {
    controls: Controls,
}

impl Player {
    pub fn state(&self) -> State {
        let v = self.controls.0.input.lock().unwrap();
        v.finished.unwrap_or(match v.mode {
            2 => State::Stopping,
            1 => State::Paused,
            _ => State::Playing,
        })
    }
    /// Last submitted video PTS relative to the video start.
    pub fn position(&self) -> Option<Duration> {
        let us = self.controls.0.position.load(Ordering::Relaxed);
        (us > 0).then(|| Duration::from_micros((us - 1) as u64))
    }
    pub fn duration(&self) -> Option<Duration> {
        self.controls.0.input.lock().unwrap().duration
    }
    pub fn stop(&self) {
        self.controls.command(true)
    }
    pub fn set_paused(&self, paused: bool) {
        let Shared { input, wake, .. } = &*self.controls.0;
        let mut v = input.lock().unwrap();
        if v.mode != 2 {
            v.mode = paused as i32;
        }
        wake.notify_one();
    }
    /// Positive or negative 60-second steps, coalesced until consumed.
    pub fn seek(&self, steps: i32) {
        if steps == 0 {
            return;
        }
        let Shared { input, wake, .. } = &*self.controls.0;
        let mut v = input.lock().unwrap();
        v.step(steps, Instant::now());
        v.held = 0;
        v.deadline = None;
        wake.notify_one();
    }
    /// Begin/end repeated seeks (-1 back, +1 forward, 0 release both).
    pub fn hold(&self, dir: i32, down: bool) {
        self.controls.arrow(dir.signum(), down)
    }
    /// Drive held seeks at the returned event-loop deadline.
    pub fn repeat(&self, now: Instant) -> Option<Instant> {
        self.controls.repeat(now)
    }
    pub fn drag(&self, down: bool) {
        self.controls.drag(down)
    }
    /// Relative drag in logical pixels and zoom in wheel steps.
    pub fn motion(&self, dx: f32, dy: f32, wheel: f32) {
        if dx.is_finite() && dy.is_finite() && wheel.is_finite() {
            self.controls.motion(dx, dy, wheel)
        }
    }
    /// Restore the default VR field of view without changing direction.
    pub fn reset_fov(&self) {
        self.controls.reset_fov()
    }
    /// Absolute VR angles in radians, vertical FOV clamped to 30–120 degrees.
    pub fn set_view(&self, yaw: f32, pitch: f32, fov: f32) {
        use std::f32::consts::FRAC_PI_2 as B;
        if ![yaw, pitch, fov].into_iter().all(f32::is_finite) {
            return;
        }
        let mut v = self.controls.0.input.lock().unwrap();
        let view = v.view.get_or_insert_with(View::default);
        view.angles = [
            yaw.clamp(-B, B),
            pitch.clamp(-B, B),
            fov.clamp(30f32.to_radians(), 120f32.to_radians()),
        ];
        view.changed = Some(Instant::now());
        self.controls.0.render.notify_one();
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.stop()
    }
}

#[derive(Default, Clone)]
struct Controls(Arc<Shared>);
#[derive(Default)]
struct Shared {
    input: Mutex<Input>,
    wake: Condvar,
    render: Condvar,
    // Zero means no frame yet, otherwise relative microseconds plus one.
    position: AtomicI64,
}
#[derive(Default)]
struct Input {
    finished: Option<State>,
    duration: Option<Duration>,
    view: Option<View>,
    frame_ready: bool,
    shutdown: bool,
    // 0 pending, 1 presented, 2 superseded, negative on renderer failure.
    result: i32,
    mode: i32,
    held: i32,
    pending: Option<i32>,
    deadline: Option<Instant>,
    issued: Option<Instant>,
    released: Option<Instant>,
    active: Option<Instant>,
}
const REPEAT: Duration = Duration::from_millis(150);

struct View {
    dragging: bool,
    angles: [f32; 3],
    changed: Option<Instant>,
}
impl Default for View {
    fn default() -> Self {
        Self {
            dragging: false,
            angles: [0., 0., 1.465],
            changed: None,
        }
    }
}

impl Controls {
    fn reset_fov(&self) {
        if let Some(view) = &mut self.0.input.lock().unwrap().view {
            view.angles[2] = View::default().angles[2];
            view.changed = Some(Instant::now());
            self.0.render.notify_one();
        }
    }

    pub fn drag(&self, down: bool) {
        if let Some(view) = &mut self.0.input.lock().unwrap().view {
            view.dragging = down;
        }
    }

    pub fn motion(&self, dx: f32, dy: f32, wheel: f32) {
        use std::f32::consts::FRAC_PI_2;
        let now = Instant::now();
        let mut state = self.0.input.lock().unwrap();
        let Some(view) = &mut state.view else { return };
        if !view.dragging && wheel == 0. {
            return;
        }
        let [yaw, pitch, fov] = view.angles;
        let bound = |a: f32| a.clamp(-FRAC_PI_2, FRAC_PI_2);
        let next = [
            bound(yaw + dx * 0.002),
            bound(pitch + dy * 0.002),
            (fov - wheel * 5f32.to_radians()).clamp(30f32.to_radians(), 120f32.to_radians()),
        ];
        if next != view.angles {
            view.angles = next;
            if view.changed.replace(now).is_none() {
                self.0.render.notify_one();
            }
        }
    }
}

// One borrowed decoder frame at a time. The producer waits for the
// renderer's acknowledgement before touching it again.
#[unsafe(export_name = "gallery_queue_video")]
extern "C" fn queue_video(s: &Controls, shutdown: bool) -> i32 {
    let Shared {
        input,
        wake,
        render,
        ..
    } = &*s.0;
    let mut v = input.lock().unwrap();
    if shutdown {
        v.shutdown = true;
        render.notify_one();
        return v.result;
    }
    if v.result < 0 {
        return v.result;
    }
    v.result = 0;
    v.frame_ready = true;
    render.notify_one();
    wake.wait_while(v, |v| v.result == 0).unwrap().result
}
#[unsafe(export_name = "gallery_draw_done")]
extern "C" fn draw_done(s: &Controls, result: i32, started: bool) {
    let mut v = s.0.input.lock().unwrap();
    v.result = result;
    if result < 0 && started {
        v.mode = 2;
    }
    s.0.wake.notify_one();
}
#[unsafe(export_name = "gallery_await_draw")]
extern "C" fn await_draw(s: &Controls, first: bool) -> bool {
    let Shared { input, render, .. } = &*s.0;
    let v = render
        .wait_while(input.lock().unwrap(), |v| {
            !v.shutdown && !v.frame_ready && (first || v.view.as_ref().unwrap().changed.is_none())
        })
        .unwrap();
    !v.shutdown
}
#[unsafe(export_name = "gallery_sample_view")]
extern "C" fn sample_view(s: &Controls, angles: &mut [f32; 3], age: &mut i64) -> bool {
    let mut v = s.0.input.lock().unwrap();
    let view = v.view.as_mut().unwrap();
    *angles = view.angles;
    *age = view
        .changed
        .take()
        .map_or(-1, |t| t.elapsed().as_micros() as i64);
    std::mem::take(&mut v.frame_ready)
}

impl Input {
    fn step(&mut self, dir: i32, now: Instant) {
        self.held = dir;
        self.pending = Some(self.pending.unwrap_or(0).saturating_add(dir));
        self.issued = Some(now);
    }

    // Shared with the native worker: play, pause/hold, stop, seek.
    fn status(&self) -> i32 {
        if self.mode == 2 {
            2
        } else if self.pending.is_some() {
            3
        } else if self.held != 0 {
            1
        } else {
            self.mode
        }
    }
}
impl Controls {
    fn arrow(&self, dir: i32, down: bool) {
        let Shared { input, wake, .. } = &*self.0;
        let mut v = input.lock().unwrap();
        if down {
            let now = Instant::now();
            v.step(dir, now);
            v.deadline = (option("SEEK_COUNT") == 0).then_some(now + REPEAT);
        } else if dir == 0 || dir == v.held {
            v.released = Some(Instant::now());
            v.held = 0;
            v.deadline = None;
        }
        wake.notify_one();
    }
    pub fn repeat(&self, now: Instant) -> Option<Instant> {
        let Shared { input, wake, .. } = &*self.0;
        let mut v = input.lock().unwrap();
        let deadline = v.deadline?;
        if now >= deadline {
            let dir = v.held;
            v.step(dir, now);
            // Keep the cadence across small event loop delays, without catch-up bursts.
            v.deadline = Some(if now >= deadline + REPEAT {
                now + REPEAT
            } else {
                deadline + REPEAT
            });
            wake.notify_one();
        }
        v.deadline
    }

    fn command(&self, stop: bool) {
        let Shared { input, wake, .. } = &*self.0;
        let mut state = input.lock().unwrap();
        if state.mode != 2 {
            state.mode = if stop { 2 } else { 1 - state.mode };
        }
        wake.notify_one();
    }
}
#[unsafe(no_mangle)]
extern "C" fn gallery_position(s: &Controls, us: i64) {
    s.0.position
        .store(us.max(0).saturating_add(1), Ordering::Relaxed);
}
#[cfg(windows)]
#[unsafe(no_mangle)]
extern "C" fn gallery_configure(
    session: &mut Session,
    s: &Controls,
    k: &mut [f32; 24],
    aspect: f32,
    angle: f32,
    mirror: i32,
    eye: i32,
    length: i64,
) {
    let eye = match session.projection {
        Projection::Auto => eye,
        Projection::Flat => 0,
        Projection::Vr180Left => 1,
        Projection::Vr180Right => 2,
    };
    let mut v = s.0.input.lock().unwrap();
    v.duration = (length > 0).then(|| Duration::from_micros(length as u64));
    if eye != 0 {
        v.view.get_or_insert_with(View::default);
    }
    let aspect = if eye != 0 { 16. / 9. } else { aspect };
    session.geometry = (aspect, angle, mirror);
    k[8] = eye as f32;
}
#[cfg(windows)]
struct Session {
    captions: captions::Overlay,
    projection: Projection,
    geometry: (f32, f32, i32),
    #[cfg(feature = "bench")]
    test_player: Controls,
    // Discard any unpresented frame before releasing the surface and queue.
    frame: Option<wgpu::SurfaceTexture>,
    surface: Arc<wgpu::Surface<'static>>,
    queue: wgpu::Queue,
    device: wgpu::Device,
    started: Instant,
    submitted: usize,
    limit: i32,
}
#[cfg(windows)]
unsafe extern "C" {
    fn gallery_play(
        session: *mut c_void,
        user: *const c_void,
        path: *const c_char,
        device: *mut c_void,
        queue: *mut c_void,
        pts: i64,
        audio_origin: i64,
        exact: bool,
        k: *mut f32,
        limit: i32,
        ring: i32,
        soft: i32,
        copy: i32,
    ) -> i32;
}
// Session has one owner at a time. VR hands it to the render thread until join.
#[unsafe(export_name = "gallery_control")]
extern "C" fn control(s: &Controls, us: i32) -> i32 {
    let Shared { input, wake, .. } = &*s.0;
    let mut state = input.lock().unwrap();
    if us < 0 {
        state = wake.wait_while(state, |v| v.status() == 1).unwrap();
    } else if us > 0 && state.status() == 0 {
        state = wake
            .wait_timeout(state, Duration::from_micros(us as u64))
            .unwrap()
            .0;
    }
    state.status()
}
#[unsafe(export_name = "gallery_take_steps")]
extern "C" fn take_steps(s: &Controls) -> i32 {
    let mut v = s.0.input.lock().unwrap();
    v.active = v.issued;
    v.pending.take().unwrap_or_default()
}
#[unsafe(export_name = "gallery_elapsed_seek")]
extern "C" fn elapsed_seek(s: &Controls, resume: i32) -> u64 {
    let v = s.0.input.lock().unwrap();
    (if resume != 0 { v.released } else { v.active }).map_or(0, |t| t.elapsed().as_micros() as u64)
}
#[cfg(windows)]
#[unsafe(export_name = "gallery_acquire")]
extern "C" fn acquire(s: &mut Session, k: &mut [f32; 24]) -> *mut c_void {
    // A superseded draw keeps its back buffer. Reuse it on the same queue
    // without consuming another DXGI frame latency token before Present.
    if s.frame.is_none() {
        let frame = match s.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(frame) | CurrentSurfaceTexture::Suboptimal(frame) => {
                frame
            }
            _ => return std::ptr::null_mut(),
        };
        if s.submitted == 0 {
            let (aspect, angle, mirror) = s.geometry;
            let cell = frame.texture.width() as f32 / frame.texture.height() as f32;
            let uv =
                |x: f32, y: f32| crop(aspect, angle, cell, if mirror != 0 { -x } else { x }, y);
            let [a, b] = uv(-0.5, -0.5);
            let [c, d] = uv(0.5, -0.5);
            let [e, f] = uv(-0.5, 0.5);
            k[..6].copy_from_slice(&[a, b, c - a, d - b, e - a, f - b]);
        }
        s.frame = Some(frame);
    }
    // The session owns the acquired texture until the native draw is submitted
    // or abandoned. The renderer only borrows its ID3D12Resource.
    unsafe {
        s.frame
            .as_ref()
            .unwrap()
            .texture
            .as_hal::<wgpu::hal::api::Dx12>()
            .map_or(std::ptr::null_mut(), |t| t.raw_resource().as_raw())
    }
}
#[cfg(windows)]
#[unsafe(export_name = "gallery_present_frame")]
extern "C" fn present_frame(s: &mut Session, ok: i32, pts_us: i64) -> bool {
    let frame = s.frame.take().unwrap();
    let mut caption = false;
    if ok != 0 {
        // SAFETY: The native full-screen draw writes every pixel and restores
        // PRESENT on this same queue. Prevent wgpu from clearing that work.
        unsafe { frame.texture.mark_externally_initialized() };
        // A final redraw (3) leaves only the video on a retained Surface.
        caption = ok != 3
            && s.captions
                .composite(&s.device, &s.queue, &frame.texture, pts_us, 0)
                .is_some();
        s.queue.present(frame);
        // Native draws bypass Queue::submit. Retire wgpu's internal present
        // submissions without waiting for the GPU, including on VR redraws.
        let _ = s.device.poll(wgpu::PollType::Poll);
        if ok != 1 {
            return caption;
        }
        s.submitted += 1;
        #[cfg(feature = "bench")]
        if s.submitted == 2 && option("VIEW_MS") > 0 {
            let p = s.test_player.clone();
            std::thread::spawn(move || {
                let mode = option("VIEW_MODE");
                let period = Duration::from_micros(option("VIEW_US").max(1) as u64);
                let start = Instant::now();
                let end = start + Duration::from_millis(option("VIEW_MS") as u64);
                if option("PLAY_PAUSE") != 0 && option("SEEK_COUNT") == 0 {
                    p.command(false);
                }
                p.drag(true);
                let mut next = start;
                let mut prev = 0.;
                let mut events = 0u64;
                while Instant::now() < end && control(&p, 0) != 2 {
                    let x = (start.elapsed().as_secs_f32() * 3.).sin();
                    let d = x - prev;
                    prev = x;
                    let dx = if mode == 1 { 0. } else { 350. * d };
                    events += 1;
                    p.motion(dx, dx * 0.5, if mode == 0 { 0. } else { 6. * d });
                    next += period;
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                }
                eprintln!("input_events={events}");
                if option("SEEK_COUNT") == 0 {
                    p.command(true);
                }
            });
        }
        #[cfg(feature = "bench")]
        if s.submitted == 2 && option("SEEK_COUNT") > 0 {
            let p = s.test_player.clone();
            std::thread::spawn(move || {
                let count = option("SEEK_COUNT");
                let period = Duration::from_millis(option("SEEK_MS").max(1) as u64);
                let span = option("SEEK_SPAN").max(1);
                let paused = option("PLAY_PAUSE") != 0;
                if paused {
                    p.command(false);
                }
                let mut next = Instant::now();
                for i in 0..count {
                    if control(&p, 0) == 2 {
                        return;
                    }
                    p.arrow(if i / span % 2 == 0 { 1 } else { -1 }, true);
                    next += period;
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                }
                if option("SEEK_EXIT") == 0 {
                    p.arrow(0, false);
                    if paused {
                        std::thread::sleep(Duration::from_millis(250));
                        p.command(false);
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
                p.command(true);
            });
        }
        #[cfg(feature = "bench")]
        if s.limit > 0 {
            if s.submitted == s.limit as usize && option("PLAY_CYCLES") > 1 {
                s.test_player.command(true);
            } else if (s.submitted == 3 || s.submitted == 8) && option("PLAY_PAUSE") != 0 {
                let p = s.test_player.clone();
                p.command(false);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(150));
                    p.command(false);
                });
            }
        }
        if s.limit != 0 && s.submitted == 1 {
            eprintln!("space_us={}", s.started.elapsed().as_micros());
        }
    }
    caption
}
fn option(name: &str) -> i32 {
    if cfg!(feature = "bench") {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_default()
    } else {
        0
    }
}
#[cfg(windows)]
impl Player {
    /// Start on a worker. Supply a matching wgpu 31 DX12 pair and a configured
    /// Bgra8Unorm surface (no outstanding frame). Until done runs on the worker,
    /// only the player may acquire, present or reconfigure this surface.
    /// Return errors cover setup. Playback errors arrive via State::Failed.
    pub fn open(
        path: &Path,
        start: Start,
        projection: Projection,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: Arc<wgpu::Surface<'static>>,
        done: impl FnOnce(State) + Send + 'static,
    ) -> Result<Self, &'static str> {
        let started = Instant::now();
        let captions = captions::Overlay::new(subtitles::Subtitles::local(path));
        let path = CString::new(format!(
            "file:{}",
            path.to_str().ok_or("Invalid Unicode path")?
        ))
        .map_err(|_| "Invalid path")?;
        let (pts, audio_origin, exact) = match start {
            Start::At(d) => (
                i64::try_from(d.as_micros()).map_err(|_| "Timestamp out of range")?,
                i64::MIN,
                false,
            ),
            Start::Frame {
                pts,
                audio_origin_us,
            } => (pts, audio_origin_us.unwrap_or(i64::MIN), true),
        };
        let (dev, q) = unsafe {
            let hal = device
                .as_hal::<wgpu::hal::api::Dx12>()
                .ok_or("Expected DX12 device")?;
            let q = queue
                .as_hal::<wgpu::hal::api::Dx12>()
                .ok_or("Expected DX12 queue")?;
            if hal.raw_queue() != q.as_raw() {
                return Err("Queue belongs to another device");
            }
            (hal.raw_device().clone(), q.as_raw().clone())
        };
        let player = Controls::default();
        let handle = Self {
            controls: player.clone(),
        };
        let mut k = [0.; 24];
        let mut session = Session {
            captions,
            #[cfg(feature = "bench")]
            test_player: player.clone(),
            frame: None,
            surface,
            queue: queue.clone(),
            device: device.clone(),
            projection,
            geometry: (1., 0., 0),
            started,
            submitted: 0,
            limit: option("PLAY_FRAMES"),
        };
        std::thread::Builder::new()
            .spawn(move || {
                #[cfg(feature = "thumbnails")]
                thumbnails::playing(true);
                let mut error = 0;
                let ring = match option("PLAY_RING") {
                    1 => 1,
                    3 => 3,
                    _ => 2,
                };
                for soft in (option("PLAY_SOFT") != 0) as i32..=1 {
                    {
                        let mut v = player.0.input.lock().unwrap();
                        v.shutdown = false;
                        v.result = 0;
                        v.frame_ready = false;
                    }
                    let result = unsafe {
                        gallery_play(
                            (&raw mut session).cast(),
                            (&raw const player).cast(),
                            path.as_ptr(),
                            dev.as_raw(),
                            q.as_raw(),
                            pts,
                            audio_origin,
                            exact,
                            k.as_mut_ptr(),
                            session.limit,
                            ring,
                            soft,
                            option("PLAY_COPY"),
                        )
                    };
                    error = result;
                    if result == 0 || control(&player, 0) == 2 || session.submitted > 0 {
                        break;
                    }
                }
                drop(session);
                drop((dev, q));
                let state = {
                    let mut v = player.0.input.lock().unwrap();
                    let state = if v.result < 0 {
                        State::Failed(v.result)
                    } else if v.mode == 2 {
                        State::Stopped
                    } else if error != 0 {
                        State::Failed(error)
                    } else {
                        State::Ended
                    };
                    v.finished = Some(state);
                    state
                };
                #[cfg(feature = "thumbnails")]
                thumbnails::playing(false);
                done(state);
            })
            .map_err(|_| "Could not start playback thread")?;
        Ok(handle)
    }
}

#[test]
fn public_controls_coalesce_and_drop_cancels() {
    let controls = Controls::default();
    let p = Player {
        controls: controls.clone(),
    };
    assert_eq!((p.position(), p.duration()), (None, None));
    gallery_position(&controls, 0);
    assert_eq!(p.position(), Some(Duration::ZERO));
    p.set_paused(true);
    p.set_paused(true);
    p.seek(2);
    p.seek(-1);
    assert_eq!(take_steps(&controls), 1);
    assert_eq!(p.state(), State::Paused);
    p.set_paused(false);
    assert_eq!(p.state(), State::Playing);
    drop(p);
    assert_eq!(control(&controls, 0), 2);
}

#[test]
fn stop_wakes_pause_and_is_terminal() {
    let p = Controls::default();
    p.command(false);
    assert_eq!(control(&p, 0), 1);
    p.command(false);
    assert_eq!(control(&p, 0), 0);
    p.command(false);
    let q = p.clone();
    let waiter = std::thread::spawn(move || control(&q, -1));
    p.command(true);
    p.command(false);
    assert_eq!(waiter.join().unwrap(), 2);
}

#[test]
fn seek_coalesces_and_preserves_pause() {
    let p = Controls::default();
    p.command(false);
    p.arrow(1, true);
    let deadline = p.repeat(Instant::now()).unwrap();
    assert_eq!(control(&p, 0), 3);
    assert_eq!(
        p.repeat(deadline - Duration::from_millis(1)),
        Some(deadline)
    );
    p.repeat(deadline);
    p.arrow(-1, true);
    p.arrow(1, false);
    assert_eq!(take_steps(&p), 1);
    p.command(false);
    assert_eq!(control(&p, 0), 1);
    p.command(false);
    p.arrow(-1, false);
    assert_eq!(control(&p, 0), 1);
    p.command(false);
    assert_eq!(control(&p, 0), 0);
    p.arrow(-1, true);
    p.command(true);
    assert_eq!(control(&p, -1), 2);
}

#[test]
fn view_is_session_local_and_coalesces_during_pause_and_seek() {
    use std::f32::consts::FRAC_PI_2;
    let p = Controls::default();
    p.drag(true);
    p.motion(100., 100., 1.);
    assert!(p.0.input.lock().unwrap().view.is_none());
    p.0.input.lock().unwrap().view = Some(View::default());
    let mut a = [0.; 3];
    let mut age = 0;
    p.motion(50., 50., 0.);
    assert!(!sample_view(&p, &mut a, &mut age));
    assert_eq!((a, age), ([0., 0., 1.465], -1));
    p.command(false);
    p.drag(true);
    p.motion(50., -50., 1.);
    p.arrow(1, true);
    p.motion(50., -50., 1.);
    assert!(await_draw(&p, false));
    assert!(!sample_view(&p, &mut a, &mut age));
    assert!(age >= 0 && (a[0] - 0.2).abs() < 1e-6 && (a[1] + 0.2).abs() < 1e-6);
    assert!((a[2] - 1.465 + 10f32.to_radians()).abs() < 1e-6);
    let [yaw, pitch, _] = a;
    p.reset_fov();
    sample_view(&p, &mut a, &mut age);
    assert_eq!(a, [yaw, pitch, 1.465]);
    p.motion(5000., -5000., 100.);
    sample_view(&p, &mut a, &mut age);
    assert_eq!(a, [FRAC_PI_2, -FRAC_PI_2, 30f32.to_radians()]);
    p.drag(false);
    p.motion(0., 0., -100.);
    sample_view(&p, &mut a, &mut age);
    assert_eq!(a[2], 120f32.to_radians());
    assert_eq!(take_steps(&p), 1);
    p.arrow(0, false);
    assert_eq!(control(&p, 0), 1);
}
