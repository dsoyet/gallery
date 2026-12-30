use super::*;
pub struct Bench {
    start: Instant,
    phase: u8,
    since: Instant,
    last: Instant,
    first: bool,
    settled: bool,
    frames: Vec<u128>,
    samples: Vec<[i64; 4]>,
    steps: usize,
    drag_ms: u128,
    steps_limit: usize,
}
impl Bench {
    pub fn new() -> Self {
        let now = Instant::now();
        if let Some(launch) = std::env::var("LAUNCH_MS")
            .ok()
            .and_then(|v| v.parse::<u128>().ok())
        {
            let wall = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis();
            eprintln!("loader_ms={}", wall.saturating_sub(launch));
        }
        Self {
            start: now,
            phase: 0,
            since: now,
            last: now,
            first: false,
            settled: false,
            frames: vec![],
            samples: vec![],
            steps: 0,
            steps_limit: std::env::var("RAPID_STEPS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(30)
                .max(1),
            drag_ms: std::env::var("DRAG_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2000),
        }
    }
    pub fn record(&mut self, t: [i64; 3], upload: Duration) {
        self.samples
            .push([t[0], t[1], t[2], upload.as_micros() as i64]);
    }
    fn advance(&mut self) {
        self.phase += 1;
        self.since = Instant::now();
        self.last = self.since;
    }
    fn report(&mut self) {
        self.frames.sort_unstable();
        let pct = |p| {
            self.frames
                .get(self.frames.len() * p / 100)
                .copied()
                .unwrap_or(0)
        };
        let mean: Vec<_> = (0..4)
            .map(|i| {
                self.samples.iter().map(|t| t[i]).sum::<i64>() / self.samples.len().max(1) as i64
            })
            .collect();
        eprintln!(
            "drag_n={} p50_us={} p95_us={} p99_us={} uploads={} mean_us(open_seek,decode,scale,upload)={mean:?} total_ms={}",
            self.frames.len(),
            pct(50),
            pct(95),
            pct(99),
            self.samples.len(),
            self.start.elapsed().as_millis()
        );
    }
}
impl App {
    pub fn measure(&mut self, el: &ActiveEventLoop, first: usize, end: usize) {
        if option("PLAY_FRAMES") != 0 {
            if self.cycles <= 0 {
                if self.clock.phase == 0 {
                    eprintln!("preview_restored={}", self.shown.is_some());
                    self.clock.advance();
                    let proxy = self.proxy.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(800));
                        let _ = proxy.send_event(Event::Finish);
                    });
                }
                return;
            }
            if self.count == 0 {
                return;
            }
            let step = option("PLAY_CYCLES").max(1) - self.cycles;
            let index = step as usize % self.count.min(self.n * self.n);
            let tick = step as usize % self.frames;
            if self.shown == Some((index, tick)) {
                eprintln!("play_index={index} sample={tick}");
                self.space()
            } else if self.failed.contains(&(index, tick)) || self.failed.contains(&(index, 0)) {
                el.exit()
            } else if self.cache.contains_key(&(index, 0))
                && (self.preview != Some(index) || self.tick != tick)
            {
                self.tick = tick;
                self.set_preview(Some(index))
            }
            return;
        }
        if self.count == 0 {
            return;
        }
        let b = &mut self.clock;
        let size = self.n * self.n;
        let ms = b.start.elapsed().as_micros() as f64 / 1000.;
        let ready = |i| self.cache.contains_key(&(i, 0)) || self.failed.contains(&(i, 0));
        if b.phase == 5 && !b.settled && (first..end).all(ready) {
            eprintln!("rapid_page_ms={}", b.since.elapsed().as_millis());
            b.settled = true;
        }
        match b.phase {
            0 => {
                if !b.first && (first..end).any(|i| self.cache.contains_key(&(i, 0))) {
                    eprintln!("files={} first_ms={ms:.2}", self.count);
                    b.first = true;
                }
                if (first..end).all(ready) {
                    eprintln!("page_ms={ms:.2}");
                    b.advance()
                }
            }
            1 => {
                if (0..(2 * size).min(self.count)).all(ready) && self.busy.is_empty() {
                    eprintln!(
                        "warm_ms={ms:.2} frames={} fps={:.1}",
                        b.samples.len(),
                        b.samples.len() as f64 * 1000. / ms
                    );
                    b.advance();
                    self.turn(1.);
                    self.gpu.as_ref().unwrap().window.request_redraw();
                }
            }
            2 => {
                if (first..end).all(ready) {
                    if !b.settled {
                        eprintln!("hit_us={}", b.since.elapsed().as_micros());
                        b.settled = true;
                    }
                    if option("CACHE_TEST") != 0 {
                        if !self.busy.is_empty() || (self.frames > 1 && self.tick == 0) {
                            return;
                        }
                        eprintln!("hot_start={} active_slot={}", self.cache.len(), self.tick);
                    }
                    b.settled = false;
                    b.advance()
                }
            }
            3 => {
                b.frames.push(b.last.elapsed().as_micros());
                b.last = Instant::now();
                if b.since.elapsed().as_millis() >= b.drag_ms {
                    b.advance();
                }
            }
            5 if self.busy.is_empty() && (first..end).all(ready) => {
                eprintln!(
                    "settle_ms={} failures={}",
                    b.since.elapsed().as_millis(),
                    self.failed.len()
                );
                b.report();
                el.exit();
            }
            _ => {}
        }
    }
    pub fn drive(&mut self, el: &ActiveEventLoop) {
        if option("PLAY_FRAMES") != 0 {
            return;
        }
        let b = &mut self.clock;
        if b.start.elapsed().as_millis() > b.drag_ms + 60000 + 50 * b.steps_limit as u128 {
            eprintln!("timeout phase={}", b.phase);
            b.report();
            std::process::exit(2)
        }
        let Some(g) = &self.gpu else { return };
        el.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(10),
        ));
        match b.phase {
            3 => {
                let pos = 0.5 + 0.499 * (b.since.elapsed().as_secs_f32() * 5.).cos();
                g.window.request_redraw();
                self.navigate(pos);
            }
            4 => {
                if b.last.elapsed() >= Duration::from_millis(15) {
                    b.last = Instant::now();
                    b.steps += 1;
                    let pages = self.count.div_ceil(self.n * self.n);
                    let page = (b.steps % pages.max(1)) as f32;
                    if b.steps == b.steps_limit {
                        b.advance()
                    }
                    g.window.request_redraw();
                    self.navigate(page)
                }
            }
            _ => g.window.request_redraw(),
        }
    }
}
