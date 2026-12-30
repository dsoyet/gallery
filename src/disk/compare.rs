use super::{Cache, Encoding, Key, Sample, format, storage};
use std::{io, path::Path, sync::atomic::Ordering, time::Instant};

#[derive(Debug, Default)]
pub struct Trial {
    pub bytes: u64,
    pub encode_us: u64,
    pub write_us: u64,
    pub read_us: u64,
    pub decode_us: u64,
}

#[derive(Debug, Default)]
pub struct Comparison {
    pub samples: u64,
    pub raw: [Trial; 3],
    pub zstd: [Trial; 3],
}

impl Comparison {
    fn record(&mut self, root: &Path, item: &storage::Entry, sample: &Sample) -> io::Result<()> {
        let key = Key {
            id: item.id,
            extent: item.extent,
            dynamic: false,
        };
        for i in 0..3 {
            let mut tests = [
                (Encoding::Raw, &mut self.raw[i]),
                (Encoding::Zstd, &mut self.zstd[i]),
            ];
            if (self.samples + i as u64) % 2 == 1 {
                tests.reverse();
            }
            for (encoding, stats) in tests {
                let start = Instant::now();
                let data = format::encode(&key, sample, encoding)?;
                stats.encode_us += start.elapsed().as_micros() as u64;
                stats.bytes += data.len() as u64;
                let (read, write_time, read_time) = storage::round_trip(root, item, &data)?;
                stats.write_us += write_time.as_micros() as u64;
                stats.read_us += read_time.as_micros() as u64;
                let start = Instant::now();
                let decoded = format::decode(item, &read);
                stats.decode_us += start.elapsed().as_micros() as u64;
                if decoded.as_ref() != Some(sample) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
        }
        self.samples += 1;
        Ok(())
    }
}

impl Cache {
    /// Worker-only diagnostic. Compare identical final thumbnails with warm
    /// filesystem reads, including checksum verification and file sync.
    pub fn compare(&self) -> io::Result<Comparison> {
        let mut report = Comparison::default();
        let root = &self.shared.root;
        let mut entries = storage::scan(root)?;
        entries.sort_unstable_by_key(|e| (e.id, e.extent));
        for item in entries {
            if self.shared.playing.load(Ordering::Relaxed)
                || self.shared.low.load(Ordering::Relaxed)
            {
                break;
            }
            let key = Key {
                id: item.id,
                extent: item.extent,
                dynamic: false,
            };
            let mut sample = None;
            let found = storage::read(root, &key, |e, data| {
                sample = format::decode(e, data);
                sample.is_some()
            })?;
            if let (Some(entry), Some(sample)) = (found, sample) {
                report.record(root, &entry, &sample)?;
                if report.samples == 4 {
                    break;
                }
            }
        }
        Ok(report)
    }
}
