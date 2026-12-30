//! Silent sparse sampling on a Grid worker. Only the XR thread submits to
//! the Vulkan queue bound to the OpenXR session.
use super::{DecoderRejected, vulkan, xr_video_close, xr_video_step};
use crate::schedule::{BATCH, PREVIEWS, sample_us};
use anyhow::{Context, Result, bail, ensure};
use ash::vk;
use std::{
    ffi::c_void,
    fs::File,
    os::fd::AsRawFd,
    path::Path,
    ptr::NonNull,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wgpu::{hal::api::Vulkan, *};

unsafe extern "C" {
    fn xr_thumbnail_open(
        device: vk::Device,
        family: u32,
        width: u32,
        height: u32,
        fd: i32,
        bytes: i64,
        source: *mut c_void,
        duration: &mut i64,
        rejected: &mut DecoderRejected,
    ) -> *mut c_void;
    fn xr_thumbnail_target(video: *mut c_void, target: vk::ImageView) -> i32;
    fn xr_thumbnail_draw(video: *mut c_void, cmd: vk::CommandBuffer, eye: i32);
}

pub(super) fn lock_decoder() -> MutexGuard<'static, ()> {
    static SLOT: Mutex<()> = Mutex::new(());
    SLOT.lock().unwrap_or_else(|e| e.into_inner())
}

struct Decoder {
    native: NonNull<c_void>,
    // Keep the attachment alive until its VkFramebuffer is destroyed.
    target: Option<TextureView>,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { xr_video_close(self.native.as_ptr(), std::ptr::null_mut()) }
    }
}

pub struct Picture {
    pub view: TextureView,
    pub pts_us: i64,
}

struct Submission {
    commands: [CommandBuffer; 2],
    done: mpsc::Sender<Option<SubmissionIndex>>,
}

pub struct Sampler {
    device: Device,
    queue: Queue,
    pending: Mutex<Option<Submission>>,
    closed: AtomicBool,
}

impl Sampler {
    pub fn new(device: &Device, queue: &Queue) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            pending: Mutex::default(),
            closed: AtomicBool::new(false),
        }
    }

    /// Call from the XR frame loop even when Grid needs no redraw.
    pub fn submit(&self) {
        let mut pending = self.pending.lock().unwrap();
        if let Some(job) = pending.take() {
            let _ = job.done.send(self.queue.submit(job.commands));
        }
    }

    /// After dropping any active player, stop sampling before tearing down XR.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        drop(lock_decoder());
    }

    fn stopped(&self, cancel: &AtomicBool) -> bool {
        cancel.load(Ordering::Relaxed) || self.closed.load(Ordering::Acquire)
    }

    /// Decode a cover or one bounded batch on a worker. Cancel active jobs
    /// before opening a player, which takes the same exclusive decoder slot.
    pub fn sample(
        &self,
        path: &Path,
        first: usize,
        frames: usize,
        [width, height]: [u32; 2],
        cancel: &AtomicBool,
    ) -> Result<Vec<Option<Picture>>> {
        let file = File::open(path)?;
        let bytes = file.metadata()?.len().try_into()?;
        self.decode(
            (file.as_raw_fd(), bytes, None),
            first,
            frames,
            [width, height],
            cancel,
        )
    }

    /// Custom compressed input. Call on a JVM-attached Grid worker.
    pub fn sample_stream(
        &self,
        reader: std::sync::Arc<dyn super::ReadAt>,
        first: usize,
        frames: usize,
        size: [u32; 2],
        cancel: &std::sync::Arc<AtomicBool>,
    ) -> Result<Vec<Option<Picture>>> {
        let source = super::stream::Source::new(reader, cancel.clone(), Default::default())?;
        let result = self.decode((-1, 0, Some(&source)), first, frames, size, cancel);
        ensure!(!source.failed(), "Thumbnail read failed");
        result
    }

    fn decode(
        &self,
        (fd, bytes, source): (i32, i64, Option<&super::stream::Source>),
        first: usize,
        frames: usize,
        [width, height]: [u32; 2],
        cancel: &AtomicBool,
    ) -> Result<Vec<Option<Picture>>> {
        ensure!(!self.stopped(cancel), "Cancelled");
        let _slot = lock_decoder();
        ensure!(!self.stopped(cancel), "Cancelled");
        let limit = self.device.limits().max_texture_dimension_2d;
        ensure!(
            first < frames
                && frames <= PREVIEWS
                && (1..=limit).contains(&width)
                && (1..=limit).contains(&height),
            "Invalid thumbnail request"
        );
        let (device, family) = vulkan(&self.device)?;
        let mut duration = 0;
        let mut rejected = DecoderRejected::default();
        let native = NonNull::new(unsafe {
            xr_thumbnail_open(
                device,
                family,
                width,
                height,
                fd,
                bytes,
                source.map_or(std::ptr::null_mut(), |s| s.ptr()),
                &mut duration,
                &mut rejected,
            )
        })
        .ok_or_else(|| rejected.or_message("Thumbnail decoder unavailable"))?;
        let mut decoder = Decoder {
            native,
            target: None,
        };
        let end = if first == 0 {
            1
        } else {
            (first + BATCH).min(frames)
        };
        let mut pictures = Vec::with_capacity(end - first);
        for index in first..end {
            if index > 0 && duration <= 0 {
                pictures.push(None);
                continue;
            }
            let mut seek = sample_us(duration, index, frames);
            let mut pts = 0;
            let deadline = Instant::now() + Duration::from_secs(4);
            let picture = loop {
                ensure!(!self.stopped(cancel), "Cancelled");
                ensure!(Instant::now() < deadline, "Thumbnail decode timeout");
                match unsafe { xr_video_step(native.as_ptr(), -1, &mut seek, 0, &mut pts) } {
                    0 => thread::sleep(Duration::from_millis(1)),
                    1 => {
                        let view = self.render(&mut decoder, width, height, cancel)?;
                        break Some(Picture { view, pts_us: pts });
                    }
                    2 => break None,
                    _ => bail!("Thumbnail decode or AHB import failed"),
                }
            };
            pictures.push(picture);
        }
        Ok(pictures)
    }

    fn render(
        &self,
        decoder: &mut Decoder,
        width: u32,
        height: u32,
        cancel: &AtomicBool,
    ) -> Result<TextureView> {
        let srgb = TextureFormat::Rgba8UnormSrgb;
        let texture = self.device.create_texture(&TextureDescriptor {
            label: Some("Video thumbnail"),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
            view_formats: &[srgb],
            texture_binding_view_dimension: None,
        });
        let target = texture.create_view(&TextureViewDescriptor {
            format: Some(srgb),
            ..Default::default()
        });
        let video = decoder.native.as_ptr();
        // Establish initialized contents and COLOR_ATTACHMENT_OPTIMAL in
        // wgpu's tracker. The raw pass starts and ends in that same layout.
        let mut init = self.device.create_command_encoder(&Default::default());
        init.begin_render_pass(&RenderPassDescriptor {
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &target,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::BLACK),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let mut draw = self.device.create_command_encoder(&Default::default());
        unsafe {
            let handle = target
                .as_hal::<Vulkan>()
                .context("Expected Vulkan view")?
                .raw_handle();
            ensure!(
                xr_thumbnail_target(video, handle) == 1,
                "Thumbnail framebuffer failed"
            );
            decoder.target = Some(target);
            draw.as_hal_mut::<Vulkan, _, _>(|hal| -> Result<()> {
                let cmd = hal.context("Expected Vulkan encoder")?.raw_handle();
                xr_thumbnail_draw(video, cmd, -2);
                Ok(())
            })?;
        }
        let (done, rx) = mpsc::channel();
        *self.pending.lock().unwrap() = Some(Submission {
            commands: [init.finish(), draw.finish()],
            done,
        });
        // Cancellation can race with submit. Withdraw only unsubmitted work.
        // Once submitted, always wait for the fence before releasing the AHB.
        let index = loop {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(result) => break result.context("Thumbnail submission failed")?,
                Err(mpsc::RecvTimeoutError::Timeout) if !self.stopped(cancel) => {}
                Err(_) => {
                    if self.pending.lock().unwrap().take().is_some() {
                        bail!("Cancelled");
                    }
                    break rx.recv()?.context("Thumbnail submission failed")?;
                }
            }
        };
        self.device.poll(PollType::Wait {
            submission_index: Some(index),
            timeout: None,
        })?;
        // The shared Canvas consumes nonlinear RGB via its unorm view.
        Ok(texture.create_view(&Default::default()))
    }
}
