//! Single-screen and stereo playback on the host's Vulkan device and queue.
mod stream;
mod surface;
pub use surface::request_device;
#[cfg(feature = "thumbnails")]
pub mod thumbnail;
pub use stream::{ReadAt, StreamOpen};

use crate::{Controls, Player, Start, State, gallery_position};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::{
    ffi::c_void,
    fs::File,
    os::fd::AsRawFd,
    path::Path,
    ptr::NonNull,
    time::{Duration, Instant},
};
use wgpu::{CommandEncoder, Device, PollType, TextureView, hal::api::Vulkan};

/// Budget and usage of the largest local heap. Query only the host's device.
pub fn memory_budget(device: &Device) -> Option<(u64, u64)> {
    let hal = unsafe { device.as_hal::<Vulkan>() }?;
    if !hal
        .enabled_device_extensions()
        .contains(&ash::ext::memory_budget::NAME)
    {
        return None;
    }
    let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    let mut props = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
    // Both structs are live throughout this Vulkan 1.1 query.
    unsafe {
        hal.shared_instance()
            .raw_instance()
            .get_physical_device_memory_properties2(hal.raw_physical_device(), &mut props);
    }
    let memory = props.memory_properties;
    let (index, _) = memory.memory_heaps[..memory.memory_heap_count as usize]
        .iter()
        .enumerate()
        .filter(|(_, h)| h.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .max_by_key(|(_, h)| h.size)?;
    let bytes = budget.heap_budget[index];
    (bytes != 0).then_some((bytes, budget.heap_usage[index]))
}

/// The hardware decoder rejected this track during AMediaCodec_configure.
/// A transient resource shortage can also cause this error.
#[repr(C)]
#[derive(Debug, Default)]
pub struct DecoderRejected {
    pub width: i32,
    pub height: i32,
    pub status: i32,
}

impl std::fmt::Display for DecoderRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Hardware decoder rejected {}x{} (AMediaCodec_configure {})",
            self.width, self.height, self.status
        )
    }
}

impl std::error::Error for DecoderRejected {}

/// The failed operation, shared by thumbnails, local files and streams.
/// A failed configuration alone does not establish a hardware limit.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum DecoderErrorKind {
    #[default]
    Init,
    Unsupported,
    Resources,
    Busy,
    Ahb,
    Vulkan,
    Read,
    ThumbnailTimeout,
    Cancelled,
    Seek,
    EndOfStream,
    Decode,
}

impl DecoderErrorKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Init => "Decoder initialization failed",
            Self::ThumbnailTimeout => "Thumbnail timed out",
            Self::Cancelled => "Thumbnail cancelled",
            Self::Seek => "No usable sample in this interval",
            Self::EndOfStream => "Video ended before the requested sample",
            Self::Decode => "Video decoding failed",
            Self::Unsupported => "Unsupported video format",
            Self::Resources => "Insufficient decoder resources",
            Self::Busy => "Decoder busy",
            Self::Ahb => "Hardware buffer unavailable",
            Self::Vulkan => "Vulkan video unavailable",
            Self::Read => "Video read failed",
        }
    }

    fn error(self) -> DecoderError {
        DecoderError {
            kind: self,
            ..Default::default()
        }
    }
}

/// Inspect with anyhow::Error::downcast_ref. Zero denotes unknown dimensions
/// or the absence of a native error code. Configure errors also retain the
/// original DecoderRejected cause.
#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct DecoderError {
    pub kind: DecoderErrorKind,
    pub width: i32,
    pub height: i32,
    pub status: i32,
    configure: bool,
}

impl std::fmt::Display for DecoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind.label())?;
        if self.width > 0 && self.height > 0 {
            write!(f, " {}x{}", self.width, self.height)?;
        }
        if self.status != 0 {
            write!(f, " (status {})", self.status)?;
        }
        Ok(())
    }
}

impl std::error::Error for DecoderError {}

impl DecoderError {
    fn or_message(self, fallback: &'static str) -> anyhow::Error {
        if self.configure {
            anyhow::Error::new(DecoderRejected {
                width: self.width,
                height: self.height,
                status: self.status,
            })
            .context(self)
        } else {
            anyhow::Error::msg(fallback).context(self)
        }
    }
}

unsafe extern "C" {
    fn xr_video_open(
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
    fn xr_video_step(
        video: *mut c_void,
        clock: i64,
        seek: &mut i64,
        paused: i32,
        pts: &mut i64,
    ) -> i32;
    fn xr_video_targets(video: *mut c_void, targets: &[vk::ImageView; 2]) -> i32;
    fn xr_video_draw(
        video: *mut c_void,
        cmd: vk::CommandBuffer,
        matrices: &[[f32; 16]; 2],
        stereo: i32,
        predicted_ns: i64,
        radians: f32,
        gpu_us: i64,
    );
    fn xr_video_close(video: *mut c_void, audio: *mut c_void);
    fn xr_video_error(video: *mut c_void) -> DecoderError;
    fn xr_video_detach(video: *mut c_void);
    fn xr_video_starved(video: *mut c_void) -> bool;
    fn xr_audio_open(fd: i32, bytes: i64, source: *mut c_void) -> *mut c_void;
    fn xr_seek_step(
        video: *mut c_void,
        audio: *mut c_void,
        request: i64,
        scrubbing: bool,
        preview: bool,
        input_us: i64,
        pts: &mut i64,
    ) -> i32;
    fn xr_audio_step(audio: *mut c_void, paused: i32, clock: &mut i64) -> i32;
    fn xr_audio_present(audio: *mut c_void, pts: i64, predicted_ns: i64);
}

pub struct Video {
    device: Device,
    native: *mut c_void,
    stream: Option<stream::Stream>,
    xr_queue: Option<wgpu::Queue>,
    audio: *mut c_void,
    #[cfg(feature = "thumbnails")]
    _decoder: Option<std::sync::MutexGuard<'static, ()>>,
    controls: Controls,
    last_display: Option<i64>,
    clock: Option<i64>,
    position: Option<i64>,
    seek: i64,
    scrubbing: bool,
    submitted: bool,
    surface_view: Option<TextureView>,
    presented: Option<i64>,
    generation: u64,
}

fn vulkan(device: &Device) -> Result<(vk::Device, u32)> {
    let hal = unsafe { device.as_hal::<Vulkan>() }.context("Expected Vulkan")?;
    for ext in [
        c"VK_ANDROID_external_memory_android_hardware_buffer",
        c"VK_EXT_queue_family_foreign",
    ] {
        ensure!(
            hal.enabled_device_extensions().contains(&ext),
            "Missing {ext:?}"
        );
    }
    Ok((hal.raw_device().handle(), hal.queue_family_index()))
}

impl Video {
    /// Decode a local video to PRIVATE gralloc buffers. Supply a Vulkan device
    /// with samplerYcbcrConversion and the surface or per-eye dimensions.
    pub fn open(
        path: &Path,
        start: Start,
        device: &Device,
        [width, height]: [u32; 2],
    ) -> Result<(Player, Self)> {
        let Start::At(at) = start else {
            anyhow::bail!("Android requires a time offset, not FFmpeg stream ticks");
        };
        let (raw, family) = vulkan(device).context(DecoderErrorKind::Vulkan.error())?;
        let file = File::open(path).context(DecoderErrorKind::Read.error())?;
        let bytes = file
            .metadata()
            .context(DecoderErrorKind::Read.error())?
            .len()
            .try_into()?;
        let mut duration = 0;
        let mut rejected = DecoderError::default();
        #[cfg(feature = "thumbnails")]
        let decoder = thumbnail::reserve_decoder(|| false)?;
        let native = NonNull::new(unsafe {
            xr_video_open(
                raw,
                family,
                width,
                height,
                file.as_raw_fd(),
                bytes,
                std::ptr::null_mut(),
                &mut duration,
                &mut rejected,
            )
        })
        .ok_or_else(|| rejected.or_message("MediaCodec initialization failed (see GalleryXR)"))?;
        let controls = Controls::default();
        if duration > 0 {
            controls.0.input.lock().unwrap().duration =
                Some(Duration::from_micros(duration as u64));
        }
        Ok((
            Player {
                controls: controls.clone(),
            },
            Self {
                device: device.clone(),
                native: native.as_ptr(),
                stream: None,
                xr_queue: None,
                audio: unsafe { xr_audio_open(file.as_raw_fd(), bytes, std::ptr::null_mut()) },
                #[cfg(feature = "thumbnails")]
                _decoder: Some(decoder),
                controls,
                last_display: None,
                clock: None,
                position: None,
                seek: if at.is_zero() {
                    -1
                } else {
                    at.as_micros().min(i64::MAX as _) as i64
                },
                scrubbing: false,
                submitted: false,
                surface_view: None,
                presented: None,
                generation: 0,
            },
        ))
    }

    /// Start a nonblocking custom-input session. Immediately move the returned
    /// opener to a worker and call StreamOpen::run there. Until then draw returns
    /// false. Stop cancels pending reads and lets the worker reclaim the session.
    pub fn open_stream(
        start: Start,
        device: &Device,
        size: [u32; 2],
    ) -> Result<(Player, Self, StreamOpen)> {
        let Start::At(at) = start else {
            anyhow::bail!("Android requires a time offset");
        };
        let (stream, opener) = stream::Stream::pair(device, size);
        let controls = Controls::default();
        Ok((
            Player {
                controls: controls.clone(),
            },
            Self {
                device: device.clone(),
                native: std::ptr::null_mut(),
                stream: Some(stream),
                xr_queue: None,
                audio: std::ptr::null_mut(),
                #[cfg(feature = "thumbnails")]
                _decoder: None,
                controls,
                last_display: None,
                clock: None,
                position: None,
                seek: at.as_micros().min(i64::MAX as _) as i64,
                scrubbing: false,
                submitted: false,
                surface_view: None,
                presented: None,
                generation: 0,
            },
            opener,
        ))
    }

    /// Use the runtime queue with an asynchronous opener. On a missed GPU
    /// deadline keep the worker's lease until the queue signals completion.
    pub fn with_xr_queue(mut self, queue: &wgpu::Queue) -> Self {
        if self.stream.is_some() {
            self.xr_queue = Some(queue.clone());
        }
        self
    }

    /// Send terminal states to the host once, then dispose the video.
    pub fn state(&self) -> State {
        let v = self.controls.0.input.lock().unwrap();
        v.finished.unwrap_or(match v.mode {
            2 => State::Stopping,
            1 => State::Paused,
            _ => State::Playing,
        })
    }

    /// Pass the live stick state each XR frame, including neutral or loss
    /// of tracking. While held, seek commands preview sync frames and audio
    /// stays muted. Release resumes from the final target. Default is false.
    pub fn set_scrubbing(&mut self, active: bool) {
        self.scrubbing = active;
    }

    fn drain(&mut self) -> Result<()> {
        if self.submitted {
            self.device
                .poll(PollType::Wait {
                    submission_index: None,
                    timeout: self.xr_queue.as_ref().map(|_| Duration::from_millis(50)),
                })
                .context("Vulkan submission fence")
                .context(DecoderErrorKind::Vulkan.error())?;
            self.submitted = false;
        }
        Ok(())
    }

    /// The selected image PTS, never a requested seek target or a stale
    /// generation. Sample after a successful draw for subtitle compositing.
    pub fn presented_us(&self) -> Option<i64> {
        self.presented
    }

    /// Monotonic seek generation for this session's subtitle timeline.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn step(&mut self, time_ns: i64, surface: vk::Format) -> Result<bool> {
        let mut v = self.controls.0.input.lock().unwrap();
        if v.finished.is_some() {
            self.presented = None;
            return Ok(false);
        }
        if v.mode == 2 {
            self.presented = None;
            v.finished = Some(State::Stopped);
            return Ok(false);
        }
        if let Some(stream) = &self.stream {
            if let Some(ready) = stream.poll(self.native.is_null())? {
                self.native = ready.native.as_ptr();
                self.audio = ready.audio;
                if ready.duration > 0 {
                    v.duration = Some(Duration::from_micros(ready.duration as u64));
                }
            }
            if self.native.is_null() {
                return Ok(false);
            }
        }
        ensure!(
            unsafe { surface::xr_video_pass(self.native, surface) } != 0,
            unsafe { xr_video_error(self.native) }
        );
        let mut request = self.last_display.is_none() && self.seek >= 0;
        let mut issued = None;
        if let Some(steps) = v.pending.take().filter(|&n| n != 0) {
            let target = crate::quest_seek::target(self.seek, self.position, v.duration, steps);
            if target != self.seek {
                self.seek = target;
                issued = v.issued.take();
                request = true;
            }
        }
        let paused = v.status() == 1;
        drop(v);
        let last = self.last_display.replace(time_ns).unwrap_or(time_ns);
        if self.seek >= 0 {
            if request {
                self.presented = None;
                self.generation += 1;
            }
            // The worker owns both codecs until status 2. The XR thread
            // touches only the last imported image and the one-slot mailbox.
            let mut pts = 0;
            let status = unsafe {
                xr_seek_step(
                    self.native,
                    self.audio,
                    if request { self.seek } else { -1 },
                    self.scrubbing,
                    self.generation == 1 && surface == vk::Format::UNDEFINED && issued.is_none(),
                    issued.map_or(-1, |t| t.elapsed().as_micros() as i64),
                    &mut pts,
                )
            };
            // The worker still owns decoder_error on a host-side timeout.
            ensure!(status != -2, DecoderErrorKind::Busy.error());
            ensure!(status >= 0, unsafe { xr_video_error(self.native) });
            if status > 0 {
                self.presented = Some(pts);
                self.position = Some(pts);
                gallery_position(&self.controls, pts);
                if status == 2 {
                    self.seek = -1;
                    self.clock = Some(pts);
                }
            }
            return Ok(self.position.is_some());
        }
        // The output clock and XrTime have independent epochs. Only use XR
        // deltas for missing, unavailable, or already drained audio tracks.
        let paused = paused && self.clock.is_some();
        let mut audio_active = false;
        if let Some(clock) = &mut self.clock {
            let hold =
                paused || (self.stream.is_some() && unsafe { xr_video_starved(self.native) });
            audio_active = unsafe { xr_audio_step(self.audio, hold.into(), clock) } != 0;
            if !audio_active && !hold {
                *clock = clock.saturating_add(time_ns.saturating_sub(last).max(0) / 1000);
            }
        }
        let mut pts = 0;
        match unsafe {
            xr_video_step(
                self.native,
                self.clock.unwrap_or(-1),
                &mut self.seek,
                paused.into(),
                &mut pts,
            )
        } {
            0 => {}
            1 => {
                self.presented = Some(pts);
                self.clock.get_or_insert(pts);
                self.position = Some(pts);
                gallery_position(&self.controls, pts);
            }
            2 if audio_active => {} // Keep the last image until output drains.
            2 => {
                self.presented = None;
                self.controls.0.input.lock().unwrap().finished = Some(State::Ended);
                return Ok(false);
            }
            _ => anyhow::bail!(unsafe { xr_video_error(self.native) }),
        }
        Ok(self.position.is_some())
    }

    /// Poll decoder/control state and render to both sRGB eye views. For a
    /// window, supply clip-from-screen matrices (XY ±1, Z 0). For VR180,
    /// supply anchor-from-clip matrices without translation and Some(swap).
    /// Returns false before the first image and on stop or end of stream.
    ///
    /// # Safety
    /// The host must pass a fresh, empty encoder and the two acquired views
    /// for this device and extent. When true is returned, submit exactly once
    /// on the host queue before the next draw or drop. Retain the swapchain
    /// views through video teardown. Do not mix raw and wgpu encoding APIs.
    pub unsafe fn draw(
        &mut self,
        encoder: &mut CommandEncoder,
        targets: &[TextureView; 2],
        matrices: [[f32; 16]; 2],
        stereo: Option<bool>,
        predicted_ns: i64,
    ) -> Result<bool> {
        unsafe { self.draw_curved(encoder, targets, matrices, stereo, predicted_ns, 0.) }
    }

    /// Like [Self::draw], with a horizontal arc in radians (0 to π).
    /// Local Z uses the same units as X, with the screen centre at Z=0.
    /// VR180 ignores curvature.
    ///
    /// # Safety
    /// The encoder and view lifetime rules of [Self::draw] apply.
    pub unsafe fn draw_curved(
        &mut self,
        encoder: &mut CommandEncoder,
        targets: &[TextureView; 2],
        matrices: [[f32; 16]; 2],
        stereo: Option<bool>,
        predicted_ns: i64,
        radians: f32,
    ) -> Result<bool> {
        let result = (|| -> Result<bool> {
            ensure!(
                stereo.is_some() || (0.0..=std::f32::consts::PI).contains(&radians),
                "Invalid video arc"
            );
            let before = Instant::now();
            self.drain()?;
            let gpu_us = before.elapsed().as_micros() as i64;
            if !self.step(predicted_ns, vk::Format::UNDEFINED)? {
                return Ok(false);
            }
            let view = |i: usize| -> Result<vk::ImageView> {
                Ok(unsafe {
                    targets[i]
                        .as_hal::<Vulkan>()
                        .context("Expected Vulkan eye view")?
                        .raw_handle()
                })
            };
            let views = [view(0)?, view(1)?];
            unsafe {
                // Complete fallible Vulkan setup before switching this encoder
                // to raw mode. A failed import leaves the host free to clear.
                ensure!(
                    xr_video_targets(self.native, &views) == 1,
                    xr_video_error(self.native)
                );
                encoder.as_hal_mut::<Vulkan, _, _>(|hal| -> Result<()> {
                    let cmd = hal.context("Expected fresh Vulkan encoder")?.raw_handle();
                    xr_video_draw(
                        self.native,
                        cmd,
                        &matrices,
                        stereo.map_or(-1, i32::from),
                        predicted_ns,
                        radians,
                        gpu_us,
                    );
                    Ok(())
                })?;
            }
            if self.seek < 0 {
                unsafe { xr_audio_present(self.audio, self.position.unwrap(), predicted_ns) };
            }
            self.submitted = true;
            Ok(true)
        })();
        if result.is_err() {
            self.presented = None;
            self.controls.0.input.lock().unwrap().finished = Some(State::Failed(-1));
        }
        result
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        if self.stream.is_some() {
            if !self.native.is_null() {
                if self.drain().is_err()
                    && let Some(queue) = self.xr_queue.take()
                {
                    let lease = self.stream.take();
                    queue.on_submitted_work_done(move || drop(lease));
                    return;
                }
                // Release references to XR images before asynchronous teardown.
                unsafe { xr_video_detach(self.native) };
            }
            return;
        }
        // A lost device has no further executing work.
        let _ = self.drain();
        // The seek worker borrows the audio handle until joined.
        unsafe { xr_video_close(self.native, self.audio) };
    }
}
