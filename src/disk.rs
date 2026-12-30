//! Persistent, final-size thumbnails. Call load/claim/flush/clear on workers.
//! The render loop only hands off completed, packed RGBA8 thumbnails.
use crate::schedule::budget::Budget;
use std::{
    collections::HashSet,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

mod compare;
pub use compare::{Comparison, Trial};
mod format;
pub mod retry;
mod storage;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Key {
    id: [u8; 16],
    extent: [u32; 2],
    dynamic: bool,
}

#[cfg(windows)]
fn space(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut free, mut total) = (0, 0);
    // Both output pointers and the nul-terminated path live through the call.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((free, total))
}

#[cfg(target_os = "android")]
fn space(path: &Path) -> io::Result<(u64, u64)> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stats = MaybeUninit::uninit();
    // statvfs initializes the output on success. Use space available to this UID.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let s = unsafe { stats.assume_init() };
    Ok((s.f_bavail * s.f_frsize, s.f_blocks * s.f_frsize))
}

impl Key {
    /// Source must be a stable, credential-free identity. Missing version
    /// information disables reuse. Params describes projection and color policy.
    pub fn new(
        source: &[u8],
        size: u64,
        modified_ns: u128,
        slot: usize,
        frames: usize,
        extent: [u32; 2],
        params: u64,
    ) -> Self {
        let mut id = [0; 16];
        if !source.is_empty()
            && size != 0
            && modified_ns != 0
            && slot < frames
            && !extent.contains(&0)
        {
            let mut hash = blake3::Hasher::new();
            hash.update(b"gallery/rgba8/format-1/sampling-1");
            hash.update(&size.to_le_bytes());
            hash.update(&modified_ns.to_le_bytes());
            hash.update(&(slot as u64).to_le_bytes());
            hash.update(&(frames as u64).to_le_bytes());
            hash.update(&params.to_le_bytes());
            hash.update(source);
            id.copy_from_slice(&hash.finalize().as_bytes()[..16]);
        }
        Self {
            id,
            extent,
            dynamic: slot != 0,
        }
    }

    #[cfg(windows)]
    pub fn windows(
        path: &Path,
        slot: usize,
        frames: usize,
        extent: [u32; 2],
        params: u64,
    ) -> Option<Self> {
        use std::{
            os::windows::{ffi::OsStrExt, fs::MetadataExt},
            time::UNIX_EPOCH,
        };
        let path = path.canonicalize().ok()?;
        let meta = path.metadata().ok()?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        let mut source: Vec<u8> = path
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect();
        source.extend_from_slice(&meta.creation_time().to_le_bytes());
        let key = Self::new(
            &source,
            meta.len(),
            modified.as_nanos(),
            slot,
            frames,
            extent,
            params,
        );
        (meta.is_file() && key.valid()).then_some(key)
    }

    /// Digest for dependency manifests. The extent is stored separately.
    pub fn identity(&self) -> [u8; 16] {
        self.id
    }

    /// Recover a previously validated cover address for deferred publication.
    pub fn from_identity(id: [u8; 16], extent: [u32; 2]) -> Self {
        Self {
            id,
            extent,
            dynamic: false,
        }
    }

    fn valid(&self) -> bool {
        self.id != [0; 16]
    }

    fn accepts(&self, [w, h]: [u32; 2]) -> bool {
        let [x, y] = self.extent;
        // Allow one pixel of rounding along the edges of a subdivided grid.
        w >= x
            && h >= y
            && (u64::from(w) * u64::from(y)).abs_diff(u64::from(h) * u64::from(x))
                <= u64::from(w.max(h))
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Sample {
    /// Optional versioned folder dependencies. Only final composites carry this.
    pub manifest: Vec<u8>,
    pub pixels: Vec<u8>,
    /// Actual dimensions of the packed RGBA8 buffer, including larger hits.
    pub extent: [u32; 2],
    pub pts: i64,
    pub video: bool,
    pub audio_origin: i64,
    pub eye: i32,
    pub mirror: bool,
    pub aspect: f32,
    pub angle: f32,
    pub projection: [f32; 2],
    pub viewport: [u32; 2],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    Raw,
    Zstd,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub hits: u64,
    pub dynamic_hits: u64,
    pub larger_hits: u64,
    pub misses: u64,
    pub reads: u64,
    pub read_bytes: u64,
    pub read_us: u64,
    pub decode_us: u64,
    pub writes: u64,
    pub written_bytes: u64,
    pub write_us: u64,
    pub encode_us: u64,
    pub raw_bytes: u64,
    pub pending: u64,
    pub entries: u64,
    pub bytes: u64,
    pub budget: u64,
    pub free: u64,
    pub evicted: u64,
    pub dropped: u64,
    pub corrupt: u64,
    pub errors: u64,
    pub reason: &'static str,
}

#[derive(Default)]
struct Pending {
    stats: Stats,
    keys: HashSet<Key>,
}

struct Shared {
    root: PathBuf,
    pending: Mutex<Pending>,
    low: AtomicBool,
    playing: AtomicBool,
}

enum Request {
    Write(Key, Sample, Option<File>),
    Flush(mpsc::Sender<()>),
    Clear(mpsc::Sender<io::Result<()>>),
    Wake,
}

#[derive(Clone)]
pub struct Cache {
    shared: Arc<Shared>,
    tx: SyncSender<Request>,
}

impl Cache {
    #[cfg(windows)]
    pub fn windows() -> Option<Self> {
        let dir = ["XDG_CACHE_HOME", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .find(|p| p.is_absolute())?;
        Some(Self::new(dir.join("gallery/thumbnails"), 32 << 30))
    }

    pub fn new(root: PathBuf, initial: u64) -> Self {
        Self::with_encoding(root, initial, Encoding::Raw)
    }

    pub fn with_encoding(root: PathBuf, initial: u64, encoding: Encoding) -> Self {
        let (tx, rx) = mpsc::sync_channel(16);
        let shared = Arc::new(Shared {
            root,
            pending: Mutex::new(Pending {
                stats: Stats {
                    budget: initial,
                    reason: "initial",
                    ..Stats::default()
                },
                ..Pending::default()
            }),
            low: AtomicBool::new(false),
            playing: AtomicBool::new(false),
        });
        let worker = shared.clone();
        if thread::Builder::new()
            .name("gallery-disk".into())
            .spawn(move || run(&worker, rx, initial, encoding))
            .is_err()
        {
            shared.pending.lock().unwrap().stats.errors += 1;
        }
        Self { shared, tx }
    }

    pub fn stats(&self) -> Stats {
        self.shared.pending.lock().unwrap().stats
    }

    pub fn set_playing(&self, playing: bool) {
        if self.shared.playing.swap(playing, Ordering::Relaxed)
            && !playing
            && self.shared.low.load(Ordering::Relaxed)
        {
            let _ = self.tx.try_send(Request::Wake);
        }
    }

    pub fn set_low_storage(&self, low: bool) {
        if self.shared.low.swap(low, Ordering::Relaxed) != low {
            let _ = self.tx.try_send(Request::Wake);
        }
    }

    /// Optional cross-process decode reservation. Check load again after
    /// acquiring, and transfer the reservation to store_claimed on a miss.
    pub fn claim(&self, key: &Key) -> Option<File> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while key.valid() && !self.shared.playing.load(Ordering::Relaxed) {
            match storage::claim(&self.shared.root, key) {
                Ok(file) => return Some(file),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        None
    }

    pub fn load(&self, key: &Key) -> Option<Sample> {
        if !key.valid() || self.shared.playing.load(Ordering::Relaxed) {
            return None;
        }
        let start = Instant::now();
        let mut sample = None;
        let mut decode = Duration::ZERO;
        let mut corrupt = 0;
        let found = storage::read(&self.shared.root, key, |entry, data| {
            let at = Instant::now();
            sample = format::decode(entry, data);
            decode += at.elapsed();
            corrupt += u64::from(sample.is_none());
            sample.is_some()
        });
        let elapsed = start.elapsed();
        let mut pending = self.shared.pending.lock().unwrap();
        let s = &mut pending.stats;
        s.reads += 1;
        s.corrupt += corrupt;
        s.decode_us += decode.as_micros() as u64;
        s.read_us += elapsed.saturating_sub(decode).as_micros() as u64;
        if let Ok(Some(entry)) = found {
            s.hits += 1;
            s.larger_hits += u64::from(entry.extent != key.extent);
            s.dynamic_hits += u64::from(key.dynamic);
            s.read_bytes += entry.bytes;
            sample
        } else {
            s.misses += 1;
            s.errors += u64::from(found.is_err());
            None
        }
    }

    pub fn store(&self, key: Key, sample: Sample) {
        self.enqueue(key, sample, None);
    }

    pub fn store_claimed(&self, key: Key, sample: Sample, claim: File) {
        self.enqueue(key, sample, Some(claim));
    }

    fn enqueue(&self, key: Key, sample: Sample, claim: Option<File>) {
        let mut p = self.shared.pending.lock().unwrap();
        let bytes = format::pending_bytes(&sample);
        // Leave capacity for visible covers when background samples pile up.
        if !key.valid()
            || !format::valid(&key, &sample)
            || self.shared.playing.load(Ordering::Relaxed)
            || self.shared.low.load(Ordering::Relaxed)
            || p.stats.pending.saturating_add(bytes) > 64 << 20
            || (key.dynamic && p.keys.len() >= 12)
            || p.keys.contains(&key)
            || self
                .tx
                .try_send(Request::Write(key, sample, claim))
                .is_err()
        {
            p.stats.dropped += 1;
            return;
        }
        p.keys.insert(key);
        p.stats.pending += bytes;
    }

    pub fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Request::Flush(tx)).is_ok() {
            let _ = rx.recv();
        }
    }

    pub fn clear(&self) -> io::Result<()> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Request::Clear(tx))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        rx.recv().map_err(|_| io::ErrorKind::BrokenPipe)?
    }
}

impl Shared {
    fn update(&self, f: impl FnOnce(&mut Stats)) {
        f(&mut self.pending.lock().unwrap().stats);
    }

    fn inventory(&self) -> io::Result<Vec<storage::Entry>> {
        let files = storage::scan(&self.root)?;
        let bytes = files.iter().map(|e| e.bytes).sum();
        self.update(|s| {
            s.bytes = bytes;
            s.entries = files.len() as u64;
        });
        Ok(files)
    }

    /// Only the writer changes occupancy. Reconcile with other processes
    /// before eviction and use the latest access times, including their hits.
    fn capacity(&self, budget: &mut Budget, refresh: bool) -> io::Result<bool> {
        let inventory = refresh.then(|| self.inventory()).transpose()?;
        let (free, total) = space(&self.root)?;
        let reserve = (total / 50).max(1 << 30);
        let low = self.low.load(Ordering::Relaxed);
        let stats = self.pending.lock().unwrap().stats;
        let target = budget.disk(
            Instant::now(),
            free,
            low,
            stats.bytes,
            stats.pending,
            reserve,
        );
        self.update(|s| {
            s.budget = target;
            s.free = free;
            s.reason = budget.reason();
        });
        let limit = target.saturating_sub(stats.pending);
        if stats.bytes > limit {
            let mut files = match inventory {
                Some(files) => files,
                None => self.inventory()?,
            };
            files.sort_unstable_by_key(|e| e.modified);
            for entry in files {
                if self.pending.lock().unwrap().stats.bytes <= limit
                    || self.playing.load(Ordering::Relaxed)
                {
                    break;
                }
                if storage::remove(&self.root, &entry)? {
                    self.update(|s| {
                        s.evicted += 1;
                        s.entries -= 1;
                        s.bytes -= entry.bytes;
                    });
                }
            }
        }
        let s = self.pending.lock().unwrap().stats;
        Ok(!low
            && free >= reserve.saturating_add(s.pending)
            && s.bytes.saturating_add(s.pending) <= target)
    }

    fn persist(
        &self,
        budget: &mut Budget,
        key: Key,
        sample: &Sample,
        encoding: Encoding,
    ) -> io::Result<bool> {
        if self.playing.load(Ordering::Relaxed)
            || self.low.load(Ordering::Relaxed)
            || !self.capacity(budget, false)?
        {
            return Ok(false);
        }
        let start = Instant::now();
        let data = format::encode(&key, sample, encoding)?;
        let encoded = start.elapsed();
        if self.playing.load(Ordering::Relaxed) || self.low.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let start = Instant::now();
        let Some((entry, previous)) =
            storage::write(&self.root, &key, &data, !sample.manifest.is_empty())?
        else {
            return Ok(false);
        };
        let written = start.elapsed();
        self.update(|s| {
            s.writes += 1;
            s.entries += u64::from(previous.is_none());
            s.bytes = s.bytes.saturating_sub(previous.unwrap_or(0)) + entry.bytes;
            s.written_bytes += entry.bytes;
            s.raw_bytes += sample.pixels.len() as u64;
            s.write_us += written.as_micros() as u64;
            s.encode_us += encoded.as_micros() as u64;
        });
        Ok(true)
    }
}

fn run(shared: &Shared, rx: mpsc::Receiver<Request>, initial: u64, encoding: Encoding) {
    let mut budget = Budget::new(initial);
    let refresh = |budget: &mut Budget| {
        if shared.capacity(budget, true).is_err() {
            shared.update(|s| s.errors += 1);
        }
    };
    if std::fs::create_dir_all(&shared.root).is_ok() {
        refresh(&mut budget);
    }
    let mut last_scan = Instant::now();
    let mut observed_low = false;
    for request in rx {
        // A full queue may drop the wakeup. The pressure flag survives it,
        // and any queued request gives the writer a chance to act on it.
        let low = shared.low.load(Ordering::Relaxed);
        if (low != observed_low || last_scan.elapsed() >= Duration::from_secs(30))
            && !shared.playing.load(Ordering::Relaxed)
        {
            refresh(&mut budget);
            observed_low = low;
            last_scan = Instant::now();
        }
        match request {
            Request::Write(key, sample, _claim) => {
                let result = shared.persist(&mut budget, key, &sample, encoding);
                let mut pending = shared.pending.lock().unwrap();
                pending.stats.pending -= format::pending_bytes(&sample);
                pending.keys.remove(&key);
                match result {
                    Ok(true) => {}
                    Ok(false) => pending.stats.dropped += 1,
                    Err(_) => pending.stats.errors += 1,
                }
            }
            Request::Wake => {}
            Request::Flush(done) => {
                if shared.inventory().is_err() {
                    shared.update(|s| s.errors += 1);
                }
                let _ = done.send(());
            }
            Request::Clear(done) => {
                let result = storage::clear(&shared.root);
                if result.is_ok() {
                    shared.update(|s| {
                        s.entries = 0;
                        s.bytes = 0;
                    });
                }
                let _ = done.send(result);
            }
        }
    }
}
