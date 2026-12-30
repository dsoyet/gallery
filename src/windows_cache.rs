//! Both Windows hosts use the same sparse FFmpeg extraction and DX12 projection.
use super::{Decoded, Picture, Renderer, Tile, drain_readbacks, persist_texture};
use crate::disk::{Cache, Key, Sample};
use std::{fs::File, path::Path, sync::OnceLock};
use wgpu::TextureView;

static DISK: OnceLock<Option<Cache>> = OnceLock::new();

pub fn cache() -> Option<&'static Cache> {
    DISK.get_or_init(Cache::windows).as_ref()
}

pub(crate) fn playing(active: bool) {
    if let Some(Some(cache)) = DISK.get() {
        cache.set_playing(active);
    }
}

/// Run at process shutdown, outside the render loop.
pub fn finish_cache() {
    if let Some(Some(cache)) = DISK.get() {
        drain_readbacks();
        cache.flush();
        #[cfg(feature = "bench")]
        eprintln!("l2 stats {:?}", cache.stats());
    }
}

/// An explicit user action, independent of browsing and playback.
pub fn clear_cache() -> std::io::Result<()> {
    if let Some(cache) = cache() {
        cache.clear()?;
    }
    Ok(())
}

pub struct Save {
    disk: &'static Cache,
    key: Key,
    claim: File,
}

pub enum Image {
    Hit(Picture),
    Miss(Option<Save>),
}

/// Called only by the file worker, before decoding a still image.
pub fn image(path: &Path, extent: [u32; 2]) -> Image {
    lookup(path, 0, 1, extent, false)
}

pub(super) fn lookup(
    path: &Path,
    slot: usize,
    frames: usize,
    extent: [u32; 2],
    video: bool,
) -> Image {
    let Some(disk) = cache() else {
        return Image::Miss(None);
    };
    // The source version fixes its color, eye order and rotation metadata.
    // Advance the policy tag whenever sampling or projection math changes.
    let policy = if video {
        u64::from_le_bytes(*b"ffvr1801")
    } else {
        u64::from_le_bytes(*b"canvas01")
    };
    let Some(key) = Key::windows(path, slot, frames, extent, policy) else {
        return Image::Miss(None);
    };
    let load = || disk.load(&key).filter(|s| s.video == video);
    if let Some(sample) = load() {
        return Image::Hit(Picture::restored(sample));
    }
    let claim = disk.claim(&key);
    // Another process may have committed between the optimistic read and claim.
    if let Some(sample) = load() {
        Image::Hit(Picture::restored(sample))
    } else {
        Image::Miss(claim.map(|claim| Save { disk, key, claim }))
    }
}

impl Save {
    pub(super) fn texture(self, renderer: &Renderer, metadata: Sample, view: &TextureView) {
        persist_texture(
            &renderer.device,
            &renderer.queue,
            self.disk,
            self.key,
            metadata,
            Some(self.claim),
            view,
        );
    }

    pub fn image(self, renderer: &Renderer, view: &TextureView, viewport: [u32; 2]) -> Tile {
        let tile = renderer.tile(view, viewport);
        self.texture(
            renderer,
            Sample {
                viewport,
                aspect: tile.aspect,
                audio_origin: i64::MIN,
                ..Default::default()
            },
            view,
        );
        tile
    }
}

impl Picture {
    pub(super) fn decoded(frame: Decoded, save: Option<Save>) -> Self {
        let mut picture = Self {
            frame,
            video: true,
            restored: None,
            save: Default::default(),
        };
        if let Some(save) = save {
            if picture.eye == 0 {
                // swscale already produced the final RGBA8 thumbnail on this worker.
                let mut sample = picture.metadata();
                sample.pixels = picture.bytes().to_vec();
                save.disk.store_claimed(save.key, sample, save.claim);
            } else {
                // The stereo eye still needs its single GPU projection.
                picture.save = Some(save).into();
            }
        }
        picture
    }

    pub(super) fn metadata(&self) -> Sample {
        Sample {
            extent: self.target,
            viewport: self.viewport,
            video: true,
            pts: self.pts,
            audio_origin: self.audio_origin,
            eye: self.eye,
            aspect: self.aspect,
            angle: self.angle,
            mirror: self.mirror != 0,
            projection: self.projection,
            ..Default::default()
        }
    }

    pub fn is_restored(&self) -> bool {
        self.restored.is_some()
    }

    pub fn restored(sample: Sample) -> Self {
        let [width, height] = sample.extent;
        Self {
            frame: Decoded {
                width,
                height,
                aspect: sample.aspect,
                angle: sample.angle,
                mirror: i32::from(sample.mirror),
                projection: sample.projection,
                pts: sample.pts,
                eye: sample.eye,
                audio_origin: sample.audio_origin,
                viewport: sample.viewport,
                target: sample.extent,
                ..Default::default()
            },
            restored: Some(sample.pixels),
            video: sample.video,
            save: Default::default(),
        }
    }
}
