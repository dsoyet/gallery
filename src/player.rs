use super::*;
use std::{
    ffi::{c_char, c_void},
    sync::{Condvar, Mutex},
};
use windows::core::Interface;

#[derive(Default, Clone)]
pub struct Player(Arc<(Mutex<Input>, Condvar, Condvar)>);
#[derive(Default)]
struct Input {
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

impl Player {
    pub fn drag(&self, down: bool) {
        if let Some(view) = &mut self.0.0.lock().unwrap().view {
            view.dragging = down;
        }
    }

    pub fn motion(&self, dx: f32, dy: f32, wheel: f32) {
        use std::f32::consts::FRAC_PI_2;
        let now = Instant::now();
        let mut state = self.0.0.lock().unwrap();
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
                self.0.2.notify_one();
            }
        }
    }
}

// One borrowed decoder frame at a time. The producer waits for the
// renderer's acknowledgement before touching it again.
#[unsafe(no_mangle)]
extern "C" fn queue_video(s: &Player, shutdown: bool) -> i32 {
    let (lock, wake, render) = &*s.0;
    let mut v = lock.lock().unwrap();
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
#[unsafe(no_mangle)]
extern "C" fn draw_done(s: &Player, result: i32, started: bool) {
    let mut v = s.0.0.lock().unwrap();
    v.result = result;
    if result < 0 && started {
        v.mode = 2;
    }
    s.0.1.notify_one();
}
#[unsafe(no_mangle)]
extern "C" fn await_draw(s: &Player, first: bool) -> bool {
    let (lock, _, render) = &*s.0;
    let v = render
        .wait_while(lock.lock().unwrap(), |v| {
            !v.shutdown && !v.frame_ready && (first || v.view.as_ref().unwrap().changed.is_none())
        })
        .unwrap();
    !v.shutdown
}
#[unsafe(no_mangle)]
extern "C" fn sample_view(s: &Player, angles: &mut [f32; 3], age: &mut i64) -> bool {
    let mut v = s.0.0.lock().unwrap();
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
impl Player {
    pub fn arrow(&self, dir: i32, down: bool) {
        let (lock, wake, _) = &*self.0;
        let mut v = lock.lock().unwrap();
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
        let (lock, wake, _) = &*self.0;
        let mut v = lock.lock().unwrap();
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

    pub fn command(&self, stop: bool) {
        let (lock, wake, _) = &*self.0;
        let mut state = lock.lock().unwrap();
        if state.mode != 2 {
            state.mode = if stop { 2 } else { 1 - state.mode };
        }
        wake.notify_one();
    }
}
struct Session {
    #[cfg(feature = "bench")]
    test_player: Player,
    surface: Arc<wgpu::Surface<'static>>,
    frame: Option<wgpu::SurfaceTexture>,
    started: Instant,
    submitted: usize,
    limit: i32,
}
unsafe extern "C" {
    fn play(
        session: *mut c_void,
        user: *const c_void,
        path: *const c_char,
        device: *mut c_void,
        queue: *mut c_void,
        pts: i64,
        audio_origin: i64,
        k: *mut f32,
        limit: i32,
        ring: i32,
        soft: i32,
        copy: i32,
    ) -> i32;
}
// Session has one owner at a time. VR hands it to the render thread until join.
#[unsafe(no_mangle)]
extern "C" fn control(s: &Player, us: i32) -> i32 {
    let (lock, wake, _) = &*s.0;
    let mut state = lock.lock().unwrap();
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
#[unsafe(no_mangle)]
extern "C" fn take_steps(s: &Player) -> i32 {
    let mut v = s.0.0.lock().unwrap();
    v.active = v.issued;
    v.pending.take().unwrap_or_default()
}
#[unsafe(no_mangle)]
extern "C" fn elapsed_seek(s: &Player, resume: i32) -> u64 {
    let v = s.0.0.lock().unwrap();
    (if resume != 0 { v.released } else { v.active }).map_or(0, |t| t.elapsed().as_micros() as u64)
}
#[unsafe(no_mangle)]
extern "C" fn acquire(s: &mut Session) -> *mut c_void {
    // A superseded draw keeps its back buffer. Reuse it on the same queue
    // without consuming another DXGI frame latency token before Present.
    if s.frame.is_none() {
        let Ok(frame) = s.surface.get_current_texture() else {
            return std::ptr::null_mut();
        };
        s.frame = Some(frame);
    }
    unsafe {
        s.frame
            .as_ref()
            .unwrap()
            .texture
            .as_hal::<wgpu::hal::api::Dx12>()
            .unwrap()
            .raw_resource()
            .as_raw()
    }
}
#[unsafe(no_mangle)]
extern "C" fn present_frame(s: &mut Session, ok: i32) {
    let frame = s.frame.take().unwrap();
    if ok != 0 {
        frame.present();
        if ok == 2 {
            return;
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
}
pub fn option(name: &str) -> i32 {
    if cfg!(feature = "bench") {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_default()
    } else {
        0
    }
}
impl App {
    pub fn space(&mut self) {
        let started = Instant::now();
        if let Some(p) = &self.player {
            p.command(false);
            return;
        }
        let Some(key) = self.shown else { return };
        let Some(t) = self.cache.get(&key) else {
            return;
        };
        let g = self.gpu.as_ref().unwrap();
        let size = g.window.inner_size();
        let cell = size.width as f32 / size.height.max(1) as f32;
        let uv =
            |x: f32, y: f32| gpu::crop(t.aspect, t.angle, cell, if t.mirror { -x } else { x }, y);
        let [a, b] = uv(-0.5, -0.5);
        let [c, d] = uv(0.5, -0.5);
        let [e, f] = uv(-0.5, 0.5);
        let mut k = [0f32; 24];
        k[..6].copy_from_slice(&[a, b, c - a, d - b, e - a, f - b]);
        k[8] = t.eye as f32;
        let pts = t.pts;
        let audio_origin = t.audio_origin;
        let path = media::local_url(&self.files[key.0]);
        let player = Player::default();
        if t.eye != 0 {
            player.0.0.lock().unwrap().view = Some(View::default());
        }
        self.player = Some(player.clone());
        self.tick = key.1;
        self.next = None;
        let proxy = self.proxy.clone();
        let device = g.device.clone();
        let mut session = Session {
            #[cfg(feature = "bench")]
            test_player: player.clone(),
            surface: g.surface.clone(),
            frame: None,
            started,
            submitted: 0,
            limit: player::option("PLAY_FRAMES"),
        };
        std::thread::spawn(move || {
            let (dev, q) = unsafe {
                let hal = device.as_hal::<wgpu::hal::api::Dx12>().unwrap();
                (hal.raw_device().clone(), hal.raw_queue().clone())
            };
            let ring = match option("PLAY_RING") {
                1 => 1,
                3 => 3,
                _ => 2,
            };
            for soft in (option("PLAY_SOFT") != 0) as i32..=1 {
                {
                    let mut v = player.0.0.lock().unwrap();
                    v.shutdown = false;
                    v.result = 0;
                    v.frame_ready = false;
                }
                let result = unsafe {
                    play(
                        (&raw mut session).cast(),
                        (&raw const player).cast(),
                        path.as_ptr(),
                        dev.as_raw(),
                        q.as_raw(),
                        pts,
                        audio_origin,
                        k.as_mut_ptr(),
                        session.limit,
                        ring,
                        soft,
                        option("PLAY_COPY"),
                    )
                };
                if result == 0 || control(&player, 0) == 2 {
                    break;
                }
                if session.submitted > 0 || soft == 1 {
                    eprintln!("Playback failed ({result})");
                    break;
                }
            }
            let _ = proxy.send_event(Event::Stopped);
        });
    }
}

#[test]
fn stop_wakes_pause_and_is_terminal() {
    let p = Player::default();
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
    let p = Player::default();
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
    let p = Player::default();
    p.drag(true);
    p.motion(100., 100., 1.);
    assert!(p.0.0.lock().unwrap().view.is_none());
    p.0.0.lock().unwrap().view = Some(View::default());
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
