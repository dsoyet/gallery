//! Silent sparse sampling on a Grid worker. Only the XR thread submits to
//! the Vulkan queue bound to the OpenXR session.
use super::{
    DecoderError, DecoderErrorKind, vulkan, xr_video_close, xr_video_detach, xr_video_error,
    xr_video_step,
};
use crate::schedule::{BATCH, PREVIEWS, batch_len, sample_us};
use anyhow::{Context, Result, bail, ensure};
use ash::vk;
use std::{
    ffi::c_void,
    fs::File,
    os::fd::AsRawFd,
    path::Path,
    ptr::NonNull,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wgpu::{hal::api::Vulkan, *};

unsafe extern "C" {
    fn xr_decoder_bytes() -> u64;
    #[cfg(feature = "xr-startup-test")]
    fn xr_thumbnail_trace(stage: u32, value: u64);
    #[cfg(feature = "xr-startup-test")]
    fn xr_thumbnail_request(video: *mut c_void, slot: u32, lo: i64, hi: i64, target: i64);
    #[cfg(feature = "xr-startup-test")]
    fn xr_thumbnail_result(video: *mut c_void, status: i32);
    #[cfg(feature = "xr-startup-test")]
    fn xr_thumbnail_gpu(slot: u32, ok: bool);
    fn xr_thumbnail_open(
        device: vk::Device,
        family: u32,
        width: u32,
        height: u32,
        fd: i32,
        bytes: i64,
        source: *mut c_void,
        duration: &mut i64,
        rejected: &mut DecoderError,
    ) -> *mut c_void;
    fn xr_thumbnail_target(video: *mut c_void, target: vk::ImageView) -> i32;
    fn xr_thumbnail_draw(video: *mut c_void, cmd: vk::CommandBuffer, eye: i32);
    fn xr_thumbnail_origin(video: *mut c_void) -> i64;
    fn xr_thumbnail_segment(video: *mut c_void, lower_us: i64, upper_us: i64);
    fn xr_thumbnail_can_retry(video: *mut c_void) -> bool;
    fn xr_thumbnail_detach_input(video: *mut c_void);
}

static SLOT: Mutex<()> = Mutex::new(());

static RETIRING: AtomicBool = AtomicBool::new(false);

// Only Grid and open workers wait. A cancelled request must never create
// another codec once the retiring owner releases the slot.
pub(super) fn reserve_decoder(cancelled: impl Fn() -> bool) -> Result<MutexGuard<'static, ()>> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        ensure!(!cancelled(), "Cancelled");
        match SLOT.try_lock() {
            Ok(slot) if !RETIRING.load(Ordering::Acquire) => return Ok(slot),
            Err(std::sync::TryLockError::Poisoned(_)) => bail!(DecoderErrorKind::Init.error()),
            _ => {}
        }
        ensure!(Instant::now() < deadline, DecoderErrorKind::Busy.error());
        thread::sleep(Duration::from_millis(2));
    }
}

struct Decoder {
    native: NonNull<c_void>,
    // Keep the attachment alive until its VkFramebuffer is destroyed.
    target: Option<(TextureView, Inflight)>,
    retiring: bool,
}
// A timed-out decoder moves exclusively to its submission completion
// callback. Nobody touches the native handles in the meantime.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { xr_video_close(self.native.as_ptr(), std::ptr::null_mut()) }
        if self.retiring {
            RETIRING.store(false, Ordering::Release);
        }
    }
}

pub struct Picture {
    pub view: TextureView,
    pub pts_us: i64,
    _inflight: Inflight,
}

/// One result per requested slot, including any gaps in a partially readable file.
pub type SlotResult = Result<Picture, DecoderErrorKind>;

fn legacy(slots: Vec<SlotResult>) -> Result<Vec<Option<Picture>>> {
    slots
        .into_iter()
        .map(|slot| match slot {
            Ok(pic) => Ok(Some(pic)),
            Err(DecoderErrorKind::EndOfStream) => Ok(None),
            Err(kind) => Err(kind.error().into()),
        })
        .collect()
}

struct Inflight {
    total: Arc<AtomicU64>,
    bytes: u64,
}

impl Drop for Inflight {
    fn drop(&mut self) {
        self.total.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

struct Submission {
    commands: [CommandBuffer; 2],
    done: mpsc::Sender<Option<SubmissionIndex>>,
}

pub struct Sampler {
    device: Device,
    queue: Queue,
    pending: Mutex<Option<Submission>>,
    inflight: Arc<AtomicU64>,
    closed: AtomicBool,
    segment_sync: bool,
}

impl Sampler {
    pub fn new(device: &Device, queue: &Queue) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            pending: Mutex::default(),
            inflight: Arc::default(),
            closed: AtomicBool::new(false),
            segment_sync: false,
        }
    }

    fn track(&self, texture: &Texture) -> Inflight {
        let bytes = crate::thumbnails::texture_bytes(texture);
        self.inflight.fetch_add(bytes, Ordering::Relaxed);
        Inflight {
            total: self.inflight.clone(),
            bytes,
        }
    }

    /// Includes completed pictures still queued for the host and targets
    /// retained by the GPU after a timeout.
    pub fn inflight_bytes(&self) -> u64 {
        self.inflight.load(Ordering::Relaxed)
    }

    /// Imported AHardwareBuffers for playback and sampling across the process.
    /// MediaCodec's private reference pool is outside this measurement.
    pub fn decoder_bytes(&self) -> u64 {
        unsafe { xr_decoder_bytes() }
    }

    pub fn restored(&self, view: TextureView, pts_us: i64) -> Picture {
        Picture {
            _inflight: self.track(view.texture()),
            view,
            pts_us,
        }
    }

    /// Upload only the final-size RGBA8 cache entry. The next host submission
    /// orders this write before the first draw on the existing queue.
    pub fn restore_rgba(
        &self,
        pixels: &[u8],
        [width, height]: [u32; 2],
        pts: i64,
    ) -> Result<Picture> {
        let limit = self.device.limits().max_texture_dimension_2d;
        ensure!(
            (1..=limit).contains(&width)
                && (1..=limit).contains(&height)
                && pixels.len() as u64 == 4 * u64::from(width) * u64::from(height),
            "Invalid cached thumbnail"
        );
        let size = Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&TextureDescriptor {
            label: Some("Cached thumbnail"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[TextureFormat::Rgba8UnormSrgb],
            texture_binding_view_dimension: None,
        });
        let picture = self.restored(texture.create_view(&Default::default()), pts);
        self.queue.write_texture(
            texture.as_image_copy(),
            pixels,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: None,
            },
            size,
        );
        Ok(picture)
    }

    /// Prefer the preceding sync sample only inside its own time slice.
    /// Static and short-GOP fallback requests retain the exact target.
    pub fn with_segment_sync(mut self) -> Self {
        self.segment_sync = true;
        self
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
        if let Err(e) = self.device.poll(PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_secs(2)),
        }) {
            eprintln!("GPU drain pending during shutdown: {e}");
        }
        if let Err(e) = reserve_decoder(|| false) {
            eprintln!("Video decoder retirement pending: {e}");
        }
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
        self.sample_range(
            path,
            first..first.saturating_add(batch_len(first, frames)),
            frames,
            [width, height],
            cancel,
        )
    }

    /// Combine at most two contiguous batches when the scheduler has spare
    /// capacity. The cover remains independent of all later sampling.
    pub fn sample_range(
        &self,
        path: &Path,
        range: std::ops::Range<usize>,
        frames: usize,
        size: [u32; 2],
        cancel: &AtomicBool,
    ) -> Result<Vec<Option<Picture>>> {
        legacy(self.sample_range_partial(path, range, frames, size, cancel)?)
    }

    pub fn sample_range_partial(
        &self,
        path: &Path,
        range: std::ops::Range<usize>,
        frames: usize,
        size: [u32; 2],
        cancel: &AtomicBool,
    ) -> Result<Vec<SlotResult>> {
        let file = File::open(path).context(DecoderErrorKind::Read.error())?;
        let bytes = file
            .metadata()
            .context(DecoderErrorKind::Read.error())?
            .len()
            .try_into()?;
        self.decode((file.as_raw_fd(), bytes, None), range, frames, size, cancel)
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
        self.sample_stream_range(
            reader,
            first..first.saturating_add(batch_len(first, frames)),
            frames,
            size,
            cancel,
        )
    }

    pub fn sample_stream_range(
        &self,
        reader: Arc<dyn super::ReadAt>,
        range: std::ops::Range<usize>,
        frames: usize,
        size: [u32; 2],
        cancel: &Arc<AtomicBool>,
    ) -> Result<Vec<Option<Picture>>> {
        legacy(self.sample_stream_range_partial(reader, range, frames, size, cancel)?)
    }

    pub fn sample_stream_range_partial(
        &self,
        reader: Arc<dyn super::ReadAt>,
        range: std::ops::Range<usize>,
        frames: usize,
        size: [u32; 2],
        cancel: &Arc<AtomicBool>,
    ) -> Result<Vec<SlotResult>> {
        let source = super::stream::Source::new(reader, cancel.clone(), Default::default())?;
        self.decode((-1, 0, Some(&source)), range, frames, size, cancel)
    }

    fn decode(
        &self,
        (fd, bytes, source): (i32, i64, Option<&super::stream::Source>),
        range: std::ops::Range<usize>,
        frames: usize,
        [width, height]: [u32; 2],
        cancel: &AtomicBool,
    ) -> Result<Vec<SlotResult>> {
        ensure!(!self.stopped(cancel), DecoderErrorKind::Cancelled.error());
        #[cfg(feature = "xr-startup-test")]
        let queued = Instant::now();
        let _slot = reserve_decoder(|| self.stopped(cancel)).map_err(|e| {
            if self.stopped(cancel) {
                DecoderErrorKind::Cancelled.error().into()
            } else {
                e
            }
        })?;
        #[cfg(feature = "xr-startup-test")]
        unsafe {
            xr_thumbnail_trace(0, queued.elapsed().as_micros() as u64)
        };
        ensure!(!self.stopped(cancel), DecoderErrorKind::Cancelled.error());
        let limit = self.device.limits().max_texture_dimension_2d;
        ensure!(
            !range.is_empty()
                && range.end <= frames
                && range.len() <= if range.start == 0 { 1 } else { 2 * BATCH }
                && frames <= PREVIEWS
                && (1..=limit).contains(&width)
                && (1..=limit).contains(&height),
            "Invalid thumbnail request"
        );
        let (device, family) = vulkan(&self.device).context(DecoderErrorKind::Vulkan.error())?;
        // Bound all work after acquiring the slot, including setup and GPU waits.
        let batch_deadline = Instant::now() + Duration::from_secs(8);
        let mut duration = 0;
        let mut rejected = DecoderError::default();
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
        .ok_or_else(|| {
            if self.stopped(cancel) {
                DecoderErrorKind::Cancelled.error().into()
            } else if source.is_some_and(|s| s.failed()) {
                DecoderErrorKind::Read.error().into()
            } else {
                rejected.or_message("Thumbnail decoder unavailable")
            }
        })?;
        let mut decoder = Some(Decoder {
            native,
            target: None,
            retiring: false,
        });
        let mut pictures = Vec::with_capacity(range.len());
        let segmented = self.segment_sync && frames > 1 && duration > 0;
        let origin = if segmented {
            unsafe { xr_thumbnail_origin(native.as_ptr()) }.max(0)
        } else {
            0
        };
        for index in range {
            if self.stopped(cancel) || decoder.is_none() {
                pictures.push(Err(DecoderErrorKind::Cancelled));
                continue;
            }
            if source.is_some_and(|s| s.failed()) {
                pictures.push(Err(DecoderErrorKind::Read));
                continue;
            }
            if index > 0 && duration <= 0 {
                pictures.push(Err(DecoderErrorKind::EndOfStream));
                continue;
            }
            if Instant::now() >= batch_deadline {
                pictures.push(Err(DecoderErrorKind::ThumbnailTimeout));
                continue;
            }
            let bounds = crate::quest_seek::interval(origin, duration, index, frames);
            if segmented {
                if bounds.is_empty() {
                    pictures.push(Err(DecoderErrorKind::Seek));
                    continue;
                }
                unsafe { xr_thumbnail_segment(native.as_ptr(), bounds.start, bounds.end) };
            }
            let target = origin.saturating_add(sample_us(duration, index, frames));
            let mut retried = false;
            let picture = loop {
                let mut seek = target;
                #[cfg(feature = "xr-startup-test")]
                unsafe {
                    xr_thumbnail_request(
                        native.as_ptr(),
                        index as u32,
                        bounds.start,
                        bounds.end,
                        seek,
                    );
                }
                let mut pts = 0;
                let allowance = if retried { 1 } else { 4 };
                let deadline = batch_deadline.min(Instant::now() + Duration::from_secs(allowance));
                let picture = loop {
                    if self.stopped(cancel) {
                        #[cfg(feature = "xr-startup-test")]
                        unsafe {
                            xr_thumbnail_result(native.as_ptr(), -3)
                        };
                        break Err(DecoderErrorKind::Cancelled);
                    }
                    if Instant::now() >= deadline {
                        #[cfg(feature = "xr-startup-test")]
                        unsafe {
                            xr_thumbnail_result(native.as_ptr(), -2)
                        };
                        break Err(DecoderErrorKind::ThumbnailTimeout);
                    }
                    let status =
                        unsafe { xr_video_step(native.as_ptr(), -1, &mut seek, 0, &mut pts) };
                    #[cfg(feature = "xr-startup-test")]
                    if status != 0 {
                        unsafe { xr_thumbnail_result(native.as_ptr(), status) };
                    }
                    match status {
                        0 => thread::sleep(Duration::from_millis(1)),
                        1 => {
                            let rendered =
                                self.render(&mut decoder, [width, height], pts, cancel, deadline);
                            if rendered.is_err()
                                && let Some(lease) = &mut decoder
                            {
                                // An unsubmitted frame has no outstanding GPU work.
                                // A submitted timeout has already moved the lease.
                                unsafe { xr_video_detach(lease.native.as_ptr()) };
                                lease.target = None;
                            }
                            #[cfg(feature = "xr-startup-test")]
                            unsafe {
                                xr_thumbnail_gpu(index as u32, rendered.is_ok())
                            };
                            break rendered.map_err(|e| {
                                if self.stopped(cancel) {
                                    DecoderErrorKind::Cancelled
                                } else {
                                    e.downcast_ref::<DecoderError>()
                                        .map_or(DecoderErrorKind::Vulkan, |e| e.kind)
                                }
                            });
                        }
                        2 => break Err(DecoderErrorKind::EndOfStream),
                        _ => break Err(unsafe { xr_video_error(native.as_ptr()) }.kind),
                    }
                };
                // A failed locator already exhausted its bounded probes. Only
                // retry a real decode, once, on a different sync candidate.
                if !retried
                    && segmented
                    && decoder.is_some()
                    && matches!(
                        picture,
                        Err(DecoderErrorKind::Decode
                            | DecoderErrorKind::Seek
                            | DecoderErrorKind::ThumbnailTimeout
                            | DecoderErrorKind::EndOfStream)
                    )
                    && !self.stopped(cancel)
                    && !source.is_some_and(|s| s.failed())
                    && Instant::now() < batch_deadline
                    && unsafe { xr_thumbnail_can_retry(native.as_ptr()) }
                {
                    retried = true;
                    continue;
                }
                break picture;
            };
            pictures.push(if picture.is_err() && self.stopped(cancel) {
                Err(DecoderErrorKind::Cancelled)
            } else if picture.is_err() && source.is_some_and(|s| s.failed()) {
                Err(DecoderErrorKind::Read)
            } else {
                picture
            });
        }
        Ok(pictures)
    }

    fn render(
        &self,
        lease: &mut Option<Decoder>,
        [width, height]: [u32; 2],
        pts_us: i64,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<Picture> {
        ensure!(!self.stopped(cancel), DecoderErrorKind::Cancelled.error());
        ensure!(
            Instant::now() < deadline,
            DecoderErrorKind::ThumbnailTimeout.error()
        );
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
            usage: TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_SRC,
            view_formats: &[srgb],
            texture_binding_view_dimension: None,
        });
        let inflight = self.track(&texture);
        let target = texture.create_view(&TextureViewDescriptor {
            format: Some(srgb),
            ..Default::default()
        });
        let decoder = lease.as_mut().unwrap();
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
                xr_video_error(video)
            );
            decoder.target = Some((target, inflight));
            draw.as_hal_mut::<Vulkan, _, _>(|hal| -> Result<()> {
                let cmd = hal.context("Expected Vulkan encoder")?.raw_handle();
                xr_thumbnail_draw(video, cmd, -2);
                Ok(())
            })?;
        }
        ensure!(!self.stopped(cancel), DecoderErrorKind::Cancelled.error());
        ensure!(
            Instant::now() < deadline,
            DecoderErrorKind::ThumbnailTimeout.error()
        );
        let (done, rx) = mpsc::channel();
        #[cfg(feature = "xr-startup-test")]
        let queued = Instant::now();
        *self.pending.lock().unwrap() = Some(Submission {
            commands: [init.finish(), draw.finish()],
            done,
        });
        // Cancellation can race with submit. Withdraw only unsubmitted work.
        // Once submitted, always wait for the fence before releasing the AHB.
        let index = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining.min(Duration::from_millis(5))) {
                Ok(result) => break result.context(DecoderErrorKind::Vulkan.error())?,
                Err(mpsc::RecvTimeoutError::Timeout)
                    if !self.stopped(cancel) && Instant::now() < deadline => {}
                Err(_) => {
                    if self.pending.lock().unwrap().take().is_some() {
                        ensure!(self.stopped(cancel), DecoderErrorKind::Vulkan.error());
                        bail!("Cancelled");
                    }
                    // submit() holds the same mutex through send(), so the
                    // result is already available if we didn't withdraw it.
                    break rx.try_recv()?.context(DecoderErrorKind::Vulkan.error())?;
                }
            }
        };
        #[cfg(feature = "xr-startup-test")]
        let submitted = Instant::now();
        #[cfg(feature = "xr-startup-test")]
        unsafe {
            xr_thumbnail_trace(1, queued.elapsed().as_micros() as u64)
        };
        // Check for preemption between short waits. A timed-out or cancelled
        // submission still owns its decoder and AHB until GPU completion.
        let until = deadline.min(Instant::now() + Duration::from_secs(2));
        let completion = loop {
            let remaining = until.saturating_duration_since(Instant::now());
            match self.device.poll(PollType::Wait {
                submission_index: Some(index.clone()),
                timeout: Some(remaining.min(Duration::from_millis(20))),
            }) {
                Err(PollError::Timeout) if !self.stopped(cancel) && Instant::now() < until => {}
                result => break result,
            }
        };
        if let Err(e) = completion {
            RETIRING.store(true, Ordering::Release);
            unsafe { xr_thumbnail_detach_input(video) };
            decoder.retiring = true;
            let retired = lease.take();
            self.queue.on_submitted_work_done(move || {
                // This notification may run inside the next XR submit.
                let _ = thread::Builder::new().spawn(move || drop(retired));
            });
            return Err(e).context(DecoderErrorKind::Vulkan.error());
        }
        #[cfg(feature = "xr-startup-test")]
        unsafe {
            xr_thumbnail_trace(2, submitted.elapsed().as_micros() as u64)
        };
        // The submission is complete. Return the AHB before seeking again.
        unsafe { xr_video_detach(video) };
        let (_, inflight) = decoder.target.take().unwrap();
        Ok(Picture {
            view: texture.create_view(&Default::default()),
            pts_us,
            _inflight: inflight,
        })
    }
}
