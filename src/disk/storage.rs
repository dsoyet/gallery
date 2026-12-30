//! Workers share shard locks across processes. Lock files never move or unlink.
use super::Key;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, Debug)]
pub(super) struct Entry {
    pub id: [u8; 16],
    pub extent: [u32; 2],
    pub bytes: u64,
    pub modified: SystemTime,
}

pub(super) fn name(id: [u8; 16], [w, h]: [u32; 2]) -> String {
    format!("g-{:032x}-{w}x{h}.thumb", u128::from_be_bytes(id))
}

fn parse(file: &str) -> Option<([u8; 16], [u32; 2])> {
    let (id, dims) = file
        .strip_prefix("g-")?
        .strip_suffix(".thumb")?
        .split_once('-')?;
    let id = u128::from_str_radix(id, 16).ok()?.to_be_bytes();
    let (w, h) = dims.split_once('x')?;
    let extent = [w.parse().ok()?, h.parse().ok()?];
    (name(id, extent) == file).then_some((id, extent))
}

pub(super) fn directory(root: &Path, shard: u8) -> io::Result<PathBuf> {
    let path = root.join(format!("{shard:02x}"));
    fs::create_dir_all(&path)?;
    if !path.symlink_metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(path)
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

pub(super) fn lock(dir: &Path, exclusive: bool) -> io::Result<File> {
    let file = open_lock(&dir.join(".gallery.lock"))?;
    if exclusive {
        file.lock()?;
    } else {
        file.lock_shared()?;
    }
    Ok(file)
}

/// A separate bounded set of locks coalesces generation without preventing
/// cache hits, commits or eviction. A busy worker can defer this request.
pub(super) fn claim(root: &Path, key: &Key) -> io::Result<File> {
    let dir = directory(root, key.id[0])?;
    let file = open_lock(&dir.join(format!(".generate-{:x}.lock", key.id[1] & 15)))?;
    file.try_lock()?;
    Ok(file)
}

fn entry(path: &Path, id: [u8; 16], extent: [u32; 2]) -> io::Result<Entry> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Entry {
        id,
        extent,
        bytes: meta.len(),
        modified: meta.modified()?,
    })
}

pub(super) fn read(
    root: &Path,
    key: &Key,
    mut validate: impl FnMut(&Entry, &[u8]) -> bool,
) -> io::Result<Option<Entry>> {
    let dir = directory(root, key.id[0])?;
    let guard = lock(&dir, false)?;
    let mut invalid = Vec::new();
    let mut check = |mut item: Entry| -> io::Result<Option<Entry>> {
        let [w, h] = item.extent;
        if w.max(h) <= 16384 && item.bytes <= u64::from(w) * u64::from(h) * 16 + 9216 {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(dir.join(name(item.id, item.extent)))?;
            let mut data = Vec::new();
            data.try_reserve_exact(item.bytes as usize)
                .map_err(io::Error::other)?;
            (&file).take(item.bytes + 1).read_to_end(&mut data)?;
            if data.len() as u64 == item.bytes && validate(&item, &data) {
                let now = SystemTime::now();
                // Distinguish a hit in the same clock tick from a stale eviction candidate.
                let touched = if item.modified == now {
                    now + Duration::from_micros(1)
                } else {
                    now
                };
                if file.set_modified(touched).is_ok() {
                    item.modified = file.metadata()?.modified()?;
                }
                return Ok(Some(item));
            }
        }
        invalid.push(item);
        Ok(None)
    };
    // An exact hit needs no directory enumeration.
    let path = dir.join(name(key.id, key.extent));
    if let Ok(exact) = entry(&path, key.id, key.extent)
        && let Some(hit) = check(exact)?
    {
        return Ok(Some(hit));
    }
    let mut candidates = Vec::new();
    for file in fs::read_dir(&dir)? {
        let file = file?;
        if let Some((id, extent)) = parse(&file.file_name().to_string_lossy())
            && id == key.id
            && extent != key.extent
            && key.accepts(extent)
            && let Ok(item) = entry(&file.path(), id, extent)
        {
            candidates.push(item);
        }
    }
    candidates.sort_unstable_by_key(|e| u64::from(e.extent[0]) * u64::from(e.extent[1]));
    let mut hit = None;
    for item in candidates {
        hit = check(item)?;
        if hit.is_some() {
            break;
        }
    }
    drop(guard);
    for item in invalid {
        let _ = remove(root, &item);
    }
    Ok(hit)
}

pub(super) fn write(
    root: &Path,
    key: &Key,
    data: &[u8],
    replace: bool,
) -> io::Result<Option<(Entry, Option<u64>)>> {
    let dir = directory(root, key.id[0])?;
    let _guard = lock(&dir, true)?;
    let path = dir.join(name(key.id, key.extent));
    let existing = entry(&path, key.id, key.extent).ok();
    if existing.is_some() && !replace {
        return Ok(None);
    }
    let temp = path.with_extension("thumb.part");
    // All writers acquire this shard exclusively, so any old part is abandoned.
    if temp.try_exists()? {
        fs::remove_file(&temp)?;
    }
    let mut file = File::create_new(&temp)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &path)?;
        #[cfg(unix)]
        File::open(&dir)?.sync_all()?;
        Ok(Some((
            entry(&path, key.id, key.extent)?,
            existing.map(|item| item.bytes),
        )))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(super) fn remove(root: &Path, candidate: &Entry) -> io::Result<bool> {
    let dir = directory(root, candidate.id[0])?;
    let _guard = lock(&dir, true)?;
    let path = dir.join(name(candidate.id, candidate.extent));
    if let Ok(item) = entry(&path, candidate.id, candidate.extent)
        && item.modified == candidate.modified
        && item.bytes == candidate.bytes
    {
        fs::remove_file(path)?;
        return Ok(true);
    }
    Ok(false)
}

fn visit(root: &Path, clear: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    if !root.try_exists()? {
        return Ok(entries);
    }
    for shard in fs::read_dir(root)? {
        let shard = shard?;
        let label = shard.file_name();
        let Some(label) = label.to_str() else {
            continue;
        };
        let Ok(index) = u8::from_str_radix(label, 16) else {
            continue;
        };
        if format!("{index:02x}") != label || !shard.file_type()?.is_dir() {
            continue;
        }
        let _guard = lock(&shard.path(), true)?;
        for file in fs::read_dir(shard.path())? {
            let file = file?;
            let label = file.file_name();
            let Some(label) = label.to_str() else {
                continue;
            };
            let temp = label.strip_suffix(".part");
            let base = temp.unwrap_or(label);
            if let Some(stem) = base.strip_suffix(".retry") {
                if parse(&format!("{stem}.thumb")).is_some_and(|(id, _)| id[0] == index)
                    && file.file_type()?.is_file()
                    && (clear
                        || temp.is_some()
                        || file
                            .metadata()?
                            .modified()?
                            .elapsed()
                            .is_ok_and(|age| age > Duration::from_secs(90_000)))
                {
                    fs::remove_file(file.path())?;
                }
                continue;
            }
            let Some((id, extent)) = parse(base) else {
                continue;
            };
            if id[0] != index || !file.file_type()?.is_file() {
                continue;
            }
            if clear || temp.is_some() {
                fs::remove_file(file.path())?;
            } else {
                entries.push(entry(&file.path(), id, extent)?);
            }
        }
    }
    Ok(entries)
}

pub(super) fn scan(root: &Path) -> io::Result<Vec<Entry>> {
    visit(root, false)
}

pub(super) fn clear(root: &Path) -> io::Result<()> {
    visit(root, true).map(drop)
}

/// Time an unpublished record on the actual volume. Its name follows the
/// regular recovery convention in case the process exits during the trial.
pub(super) fn round_trip(
    root: &Path,
    item: &Entry,
    data: &[u8],
) -> io::Result<(Vec<u8>, Duration, Duration)> {
    let dir = directory(root, item.id[0])?;
    let _guard = lock(&dir, true)?;
    let temp = dir
        .join(name(item.id, item.extent))
        .with_extension("thumb.part");
    let start = Instant::now();
    let mut file = File::create_new(&temp)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        let written = start.elapsed();
        let start = Instant::now();
        let read = fs::read(&temp)?;
        Ok((read, written, start.elapsed()))
    })();
    fs::remove_file(temp)?;
    result
}
