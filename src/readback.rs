//! Persist only final, scaled Grid textures. The host thread owns submission.
use crate::disk::{Cache, Key, Sample};
use std::{
    fs::File,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    time::Duration,
};
use wgpu::*;

type Work = Box<dyn FnOnce() + Send>;
static WRITER: OnceLock<Option<SyncSender<Work>>> = OnceLock::new();
static STAGING: AtomicU64 = AtomicU64::new(0);

struct Reservation(u64);
impl Drop for Reservation {
    fn drop(&mut self) {
        STAGING.fetch_sub(self.0, Ordering::Relaxed);
    }
}

pub fn staging_bytes() -> u64 {
    STAGING.load(Ordering::Relaxed)
}

/// Pass the actual pre-projection metadata, but never the full decoder texture.
/// The caller has already submitted the last write to this thumbnail.
pub fn persist_texture(
    device: &Device,
    queue: &Queue,
    cache: &'static Cache,
    key: Key,
    mut sample: Sample,
    claim: Option<File>,
    view: &TextureView,
) {
    let texture = view.texture();
    let bgra = match texture.format() {
        TextureFormat::Bgra8Unorm => true,
        TextureFormat::Rgba8Unorm => false,
        _ => return,
    };
    if !texture.usage().contains(TextureUsages::COPY_SRC) {
        return;
    }
    let Some(writer) = WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Work>(12);
        std::thread::Builder::new()
            .name("thumbnail-readback".into())
            .spawn(move || {
                for work in rx {
                    work();
                }
            })
            .ok()
            .map(|_| tx)
    }) else {
        return;
    };
    let [width, height] = [texture.width(), texture.height()];
    let pitch = (width * 4).next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT);
    let size = u64::from(pitch) * u64::from(height);
    // This bounds transient staging only. Do not stall rendering to drain it.
    if STAGING
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n + size <= 64 << 20).then_some(n + size)
        })
        .is_err()
    {
        return;
    }
    let reservation = Reservation(size);
    let buffer = device.create_buffer(&BufferDescriptor {
        label: Some("thumbnail readback"),
        size,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &buffer,
            layout: TexelCopyBufferLayout {
                bytes_per_row: Some(pitch),
                ..Default::default()
            },
        },
        texture.size(),
    );
    let Some(submission) = queue.submit([encoder.finish()]) else {
        return;
    };
    let device = device.clone();
    let _ = writer.try_send(Box::new(move || {
        let _reservation = reservation;
        let slice = buffer.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        if device
            .poll(PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(2)),
            })
            .is_err()
            || !matches!(rx.recv_timeout(Duration::from_secs(1)), Ok(Ok(())))
        {
            return;
        }
        let Ok(mapped) = slice.get_mapped_range() else {
            return;
        };
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for row in mapped.chunks_exact(pitch as usize) {
            pixels.extend_from_slice(&row[..width as usize * 4]);
        }
        drop(mapped);
        buffer.unmap();
        if bgra {
            for rgba in pixels.as_chunks_mut::<4>().0 {
                rgba.swap(0, 2);
            }
        }
        sample.extent = [width, height];
        sample.pixels = pixels;
        if let Some(lock) = claim {
            cache.store_claimed(key, sample, lock);
        } else {
            cache.store(key, sample);
        }
    }));
}

/// Shutdown only. Wait for already submitted readbacks before flushing the L2 writer.
pub fn drain_readbacks() {
    if let Some(Some(writer)) = WRITER.get() {
        let (tx, rx) = mpsc::channel::<()>();
        if writer.send(Box::new(move || drop(tx))).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(4));
        }
    }
}
