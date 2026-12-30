use super::*;
use std::fs;

fn sample() -> Sample {
    Sample {
        manifest: vec![],
        pixels: [1, 83, 255, 13].repeat(40 * 16),
        extent: [40, 16],
        pts: 9_876_543_210,
        video: true,
        audio_origin: -44_100,
        eye: -1,
        mirror: true,
        aspect: 1.777,
        angle: 90.,
        projection: [0.8, 0.6],
        viewport: [32, 16],
    }
}

fn key(slot: usize) -> Key {
    Key::new(b"share/file", 47, 351, slot, 10, [32, 16], 0)
}

fn directory(label: &str) -> PathBuf {
    let path = std::env::current_dir()
        .unwrap()
        .join("target")
        .join(format!("gallery-disk-{}-{label}", std::process::id()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::create_dir(&path).unwrap();
    path
}

#[test]
fn lossless_reopen_and_compatible_size() {
    let root = directory("reopen");
    let writer = Cache::with_encoding(root.clone(), 32 << 30, Encoding::Zstd);
    let k = key(3);
    let lock = writer.claim(&k).unwrap();
    assert_eq!(
        storage::claim(&root, &k).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    writer.store_claimed(k, sample(), lock);
    writer.store(k, sample());
    writer.flush();
    let stats = writer.stats();
    assert_eq!((stats.writes, stats.entries, stats.pending), (1, 1, 0));
    assert!(stats.written_bytes < stats.raw_bytes);
    drop(writer);

    let reader = Cache::new(root.clone(), 32 << 30);
    let smaller = Key {
        extent: [16, 8],
        ..k
    };
    assert_eq!(reader.load(&smaller), Some(sample()));
    assert_eq!(reader.stats().larger_hits, 1);
    let comparison = reader.compare().unwrap();
    assert_eq!(comparison.samples, 1);
    assert!(comparison.zstd[0].bytes < comparison.raw[0].bytes);
    assert_eq!(reader.stats().hits, 1);
    for changed in [
        key(4),
        Key {
            extent: [64, 32],
            ..k
        },
        Key {
            extent: [16, 16],
            ..k
        },
        Key::new(b"share/file", 47, 0, 3, 10, [32, 16], 0),
        Key::new(b"share/file", 47, 352, 3, 10, [32, 16], 0),
        Key::new(b"share/file", 47, 351, 3, 10, [32, 16], 1),
        Key::new(b"other/file", 47, 351, 3, 10, [32, 16], 0),
    ] {
        assert!(reader.load(&changed).is_none());
    }
    reader.flush();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovery_pressure_and_isolated_clear() {
    let root = directory("recovery");
    let k = key(0);
    let cache = Cache::new(root.clone(), 8 << 30);
    cache.store(k, sample());
    cache.flush();
    assert_eq!(cache.load(&k), Some(sample()));
    let shard = root.join(format!("{:02x}", k.id[0]));
    let path = shard.join(format!("g-{:032x}-32x16.thumb", u128::from_be_bytes(k.id)));
    let tmp = path.with_extension("thumb.part");
    let other = shard.join("unrelated.part");
    let mut broken = fs::read(&path).unwrap();
    broken[24] ^= 1; // Even a single changed PTS bit invalidates the record.
    fs::write(&path, broken).unwrap();
    fs::write(&tmp, []).unwrap();
    fs::write(&other, []).unwrap();
    drop(cache);

    let cache = Cache::new(root.clone(), 8 << 30);
    cache.flush();
    assert!(!tmp.exists());
    assert!(cache.load(&k).is_none());
    assert_eq!(cache.stats().corrupt, 1);
    cache.store(k, sample());
    cache.store(key(1), sample());
    cache.flush();
    assert_eq!(cache.load(&k), Some(sample()));
    cache.set_playing(true);
    cache.store(key(2), sample());
    cache.set_playing(false);
    assert_eq!(cache.stats().dropped, 1);
    // Simulate a full queue dropping the wakeup. The next queued request
    // must still observe pressure and reclaim the older half.
    cache.shared.low.store(true, Ordering::Relaxed);
    cache.flush();
    assert_eq!((cache.stats().evicted, cache.stats().entries), (1, 1));
    cache.clear().unwrap();
    assert!(storage::scan(&root).unwrap().is_empty());
    assert!(other.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn folders_replace_one_record_and_preserve_child_samples() {
    let dir = directory("folder");
    let store = Cache::new(dir.clone(), 32 << 30);
    let mut tile = sample();
    tile.video = false;
    tile.manifest = vec![1, 2, 3];
    store.store(key(0), tile);
    store.store(key(1), sample());
    store.flush();
    let mut old = store.load(&key(0)).unwrap();
    assert_eq!(old.manifest, [1, 2, 3]);
    let size = store.stats().bytes;
    old.manifest.push(4);
    store.store(key(0), old);
    store.flush();
    assert_eq!(store.stats().bytes, size + 1);
    assert_eq!(store.stats().entries, 2);
    assert_eq!(store.load(&key(0)).unwrap().manifest, [1, 2, 3, 4]);
    assert_eq!(store.load(&key(1)).unwrap(), sample());
    store.clear().unwrap();
    drop(store);
    fs::remove_dir_all(dir).unwrap();
}
