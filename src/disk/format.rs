//! One record per sample. A folder may include bounded dependency metadata.
use super::{Encoding, Key, Sample, storage::Entry};
use std::io;

const MAGIC: &[u8; 8] = b"GLRYT01\0";
pub(super) const HEADER: usize = 80;
const VIDEO: u32 = 1;
const MIRROR: u32 = 2;
const ZSTD: u32 = 4;
const FOLDER: u32 = 8;
const MAX_MANIFEST: usize = 8192;

pub(super) fn pending_bytes(sample: &Sample) -> u64 {
    (HEADER
        + sample.pixels.len()
        + sample.manifest.len()
        + if sample.manifest.is_empty() { 0 } else { 2 }) as u64
}

fn length([w, h]: [u32; 2], [x, y]: [u32; 2]) -> Option<usize> {
    let bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
    (bytes != 0 && x.max(y) <= 16384 && bytes <= u64::from(x) * u64::from(y) * 16)
        .then_some(bytes as usize)
}

pub(super) fn valid(key: &Key, sample: &Sample) -> bool {
    length(sample.extent, key.extent) == Some(sample.pixels.len())
        && sample.manifest.len() <= MAX_MANIFEST
        && (!sample.video || sample.manifest.is_empty())
}

// Bind the requested size and source digest to the actual PTS and payload.
fn checksum(id: [u8; 16], [w, h]: [u32; 2], data: &[u8]) -> [u8; 16] {
    let mut hash = blake3::Hasher::new();
    hash.update(&id);
    hash.update(&w.to_le_bytes());
    hash.update(&h.to_le_bytes());
    hash.update(data);
    hash.finalize().as_bytes()[..16].try_into().unwrap()
}

pub(super) fn encode(key: &Key, s: &Sample, encoding: Encoding) -> io::Result<Vec<u8>> {
    let mut flags = (u32::from(s.video) * VIDEO) | (u32::from(s.mirror) * MIRROR);
    if !s.manifest.is_empty() {
        if s.manifest.len() > MAX_MANIFEST || s.video {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        flags |= FOLDER;
    }
    let compressed = if encoding == Encoding::Zstd {
        Some(zstd::bulk::compress(&s.pixels, 1)?)
    } else {
        None
    };
    let payload = match compressed.as_deref() {
        Some(data) if data.len() < s.pixels.len() => {
            flags |= ZSTD;
            data
        }
        _ => &s.pixels,
    };
    let mut data = Vec::with_capacity(HEADER + payload.len());
    data.extend_from_slice(&[0; 16]);
    data.extend_from_slice(MAGIC);
    data.extend_from_slice(&s.pts.to_le_bytes());
    data.extend_from_slice(&s.audio_origin.to_le_bytes());
    data.extend_from_slice(&s.eye.to_le_bytes());
    data.extend_from_slice(&flags.to_le_bytes());
    for v in [s.aspect, s.angle, s.projection[0], s.projection[1]] {
        data.extend_from_slice(&v.to_le_bytes());
    }
    for v in s.viewport.into_iter().chain(s.extent) {
        data.extend_from_slice(&v.to_le_bytes());
    }
    debug_assert_eq!(data.len(), HEADER);
    if !s.manifest.is_empty() {
        data.extend_from_slice(&(s.manifest.len() as u16).to_le_bytes());
        data.extend_from_slice(&s.manifest);
    }
    data.extend_from_slice(payload);
    let sum = checksum(key.id, key.extent, &data[16..]);
    data[..16].copy_from_slice(&sum);
    Ok(data)
}

pub(super) fn decode(entry: &Entry, data: &[u8]) -> Option<Sample> {
    let body = data.get(HEADER..)?;
    if &data[16..24] != MAGIC || data[..16] != checksum(entry.id, entry.extent, &data[16..]) {
        return None;
    }
    let u32_at = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
    let f32_at = |i| f32::from_bits(u32_at(i));
    let extent = [u32_at(72), u32_at(76)];
    let bytes = length(extent, entry.extent)?;
    let flags = u32_at(44);
    let (manifest, body) = if flags & FOLDER != 0 {
        let n = u16::from_le_bytes(body.get(..2)?.try_into().ok()?) as usize;
        if !(1..=MAX_MANIFEST).contains(&n) || flags & VIDEO != 0 {
            return None;
        }
        (body.get(2..2 + n)?.to_vec(), body.get(2 + n..)?)
    } else {
        (Vec::new(), body)
    };
    let pixels = if flags & ZSTD != 0 {
        zstd::bulk::decompress(body, bytes).ok()?
    } else {
        body.to_vec()
    };
    if pixels.len() != bytes {
        return None;
    }
    Some(Sample {
        manifest,
        pixels,
        extent,
        pts: i64::from_le_bytes(data[24..32].try_into().unwrap()),
        audio_origin: i64::from_le_bytes(data[32..40].try_into().unwrap()),
        eye: u32_at(40) as i32,
        video: flags & VIDEO != 0,
        mirror: flags & MIRROR != 0,
        aspect: f32_at(48),
        angle: f32_at(52),
        projection: [f32_at(56), f32_at(60)],
        viewport: [u32_at(64), u32_at(68)],
    })
}
