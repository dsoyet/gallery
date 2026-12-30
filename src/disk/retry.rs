//! Short-lived negative results use the same source, policy, slot and size
//! as the positive entry. A verified thumbnail always takes precedence.
use super::{Cache, Key, storage};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug)]
pub struct Retry {
    pub cause: u8,
    pub attempts: u8,
    pub delay: Duration,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn read(path: &Path, now: u64) -> Option<Retry> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() != 16 {
        return None;
    }
    let bytes: [u8; 16] = fs::read(path).ok()?.try_into().ok()?;
    let deadline = u64::from_le_bytes(bytes[8..].try_into().ok()?);
    // Discard damaged records, backwards clock jumps and stale retry counts.
    if &bytes[..6] != b"GLRT01" || deadline > now + 3600 || now > deadline + 86400 {
        return None;
    }
    Some(Retry {
        cause: bytes[6],
        attempts: bytes[7],
        delay: Duration::from_secs(deadline.saturating_sub(now)),
    })
}

impl Cache {
    fn marker(&self, key: &Key) -> Option<PathBuf> {
        key.valid().then(|| {
            self.shared
                .root
                .join(format!("{:02x}", key.id[0]))
                .join(storage::name(key.id, key.extent))
                .with_extension("retry")
        })
    }

    /// Worker only, after both caches missed. A zero delay permits a new
    /// attempt but preserves its count across process restarts.
    pub fn retry(&self, key: &Key) -> Option<Retry> {
        let path = self.marker(key)?;
        if !path.is_file() {
            return None;
        }
        let _lock = storage::lock(path.parent()?, false).ok()?;
        read(&path, now())
    }

    /// Worker only. Cancellations must never be recorded as failures.
    pub fn record_failure(&self, key: &Key, cause: u8, initial: Duration) -> io::Result<Retry> {
        let path = self.marker(key).ok_or(io::ErrorKind::InvalidInput)?;
        let dir = storage::directory(&self.shared.root, key.id[0])?;
        let _lock = storage::lock(&dir, true)?;
        let now = now();
        let attempts = read(&path, now)
            .filter(|r| r.cause == cause)
            .map_or(1, |r| r.attempts.saturating_add(1));
        let delay = initial
            .as_secs()
            .saturating_mul(1 << (attempts - 1).min(10))
            .clamp(1, 3600);
        let temp = path.with_extension("retry.part");
        let _ = fs::remove_file(&temp);
        let mut file = File::create_new(&temp)?;
        file.write_all(b"GLRT01")?;
        file.write_all(&[cause, attempts])?;
        file.write_all(&(now + delay).to_le_bytes())?;
        drop(file);
        fs::rename(temp, path)?;
        Ok(Retry {
            cause,
            attempts,
            delay: Duration::from_secs(delay),
        })
    }

    pub fn recovered(&self, key: &Key) {
        if let Some(path) = self.marker(key)
            && let Some(dir) = path.parent()
            && let Ok(_lock) = storage::lock(dir, true)
        {
            let _ = fs::remove_file(path);
        }
    }
}

#[test]
fn retry_survives_reopen_but_isolated_by_slot_and_version() {
    let path = std::env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("gallery-retry-{}", std::process::id()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::create_dir(&path).unwrap();
    let key = |slot, time| Key::new(b"media", 42, time, slot, 10, [16, 16], 7);
    let cache = Cache::new(path.clone(), 8 << 30);
    let gap = key(8, 41);
    let first = cache
        .record_failure(&gap, 9, Duration::from_secs(120))
        .unwrap();
    assert_eq!(first.attempts, 1);
    cache.flush();
    drop(cache);
    let cache = Cache::new(path.clone(), 8 << 30);
    let record = cache.retry(&gap).unwrap();
    assert_eq!(record.cause, 9);
    assert!(!record.delay.is_zero() && record.delay <= first.delay);
    assert!(cache.retry(&key(7, 41)).is_none());
    assert!(cache.retry(&key(8, 42)).is_none());
    let second = cache.record_failure(&gap, 9, first.delay).unwrap();
    assert_eq!(second.delay, first.delay * 2);
    assert_eq!(
        read(&cache.marker(&gap).unwrap(), now() + 241)
            .unwrap()
            .delay,
        Duration::ZERO
    );
    cache.recovered(&gap);
    assert!(cache.retry(&gap).is_none());
    cache.flush();
    fs::remove_dir_all(path).unwrap();
}
