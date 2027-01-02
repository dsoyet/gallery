//! Quest playback in the host's OpenXR frame loop. No private device or queue.
use crate::{Controls, Player, Start, State, gallery_position};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::{ffi::c_void, fs::File, os::fd::AsRawFd, path::Path, ptr::NonNull, time::Duration};
use wgpu::{CommandEncoder, Device, PollType, TextureView, hal::api::Vulkan};

unsafe extern "C" {
    fn xr_video_open(
        device: vk::Device,
        family: u32,
        width: u32,
        height: u32,
        fd: i32,
        bytes: i64,
        duration: &mut i64,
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
    );
    fn xr_video_close(video: *mut c_void);
}

pub struct Video {
    device: Device,
    native: NonNull<c_void>,
    controls: Controls,
    last_display: Option<i64>,
    clock: Option<i64>,
    position: Option<i64>,
    seek: i64,
    submitted: bool,
}

impl Video {
    /// Decode a local video to PRIVATE gralloc buffers. Supply the XR device
    /// (samplerYcbcrConversion enabled) and per-eye swapchain dimensions.
    pub fn open(
        path: &Path,
        start: Start,
        device: &Device,
        [width, height]: [u32; 2],
    ) -> Result<(Player, Self)> {
        let Start::At(at) = start else {
            anyhow::bail!("Android requires a time offset, not FFmpeg stream ticks");
        };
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
        let file = File::open(path)?;
        let mut duration = 0;
        let native = NonNull::new(unsafe {
            xr_video_open(
                hal.raw_device().handle(),
                hal.queue_family_index(),
                width,
                height,
                file.as_raw_fd(),
                file.metadata()?.len().try_into()?,
                &mut duration,
            )
        })
        .context("MediaCodec initialization failed (see GalleryXR)")?;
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
                native,
                controls,
                last_display: None,
                clock: None,
                position: None,
                seek: if at.is_zero() {
                    -1
                } else {
                    at.as_micros().min(i64::MAX as _) as i64
                },
                submitted: false,
            },
        ))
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

    fn drain(&mut self) -> Result<()> {
        if self.submitted {
            self.device
                .poll(PollType::wait_indefinitely())
                .context("Vulkan submission fence")?;
            self.submitted = false;
        }
        Ok(())
    }

    fn step(&mut self, time_ns: i64) -> Result<bool> {
        self.drain()?;
        let mut v = self.controls.0.input.lock().unwrap();
        if v.finished.is_some() {
            return Ok(false);
        }
        if v.mode == 2 {
            v.finished = Some(State::Stopped);
            return Ok(false);
        }
        if let Some(steps) = v.pending.take() {
            let end = v
                .duration
                .map_or(i64::MAX, |d| (d.as_micros() as i64 - 1).max(0));
            let base = if self.seek >= 0 {
                self.seek
            } else {
                self.position.unwrap_or(0)
            };
            self.seek = base
                .saturating_add(i64::from(steps) * 60_000_000)
                .clamp(0, end);
            self.clock = None;
        }
        let paused = v.status() == 1 && self.clock.is_some();
        drop(v);
        if let Some(last) = self.last_display.replace(time_ns)
            && let Some(clock) = &mut self.clock
            && !paused
        {
            *clock = clock.saturating_add(time_ns.saturating_sub(last).max(0) / 1000);
        }
        let mut pts = 0;
        match unsafe {
            xr_video_step(
                self.native.as_ptr(),
                self.clock.unwrap_or(-1),
                &mut self.seek,
                paused.into(),
                &mut pts,
            )
        } {
            0 => {}
            1 => {
                self.clock.get_or_insert(pts);
                self.position = Some(pts);
                gallery_position(&self.controls, pts);
            }
            2 => {
                self.controls.0.input.lock().unwrap().finished = Some(State::Ended);
                return Ok(false);
            }
            _ => anyhow::bail!("MediaCodec/AHardwareBuffer import failed (see GalleryXR)"),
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
        let result = (|| -> Result<bool> {
            if !self.step(predicted_ns)? {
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
                    xr_video_targets(self.native.as_ptr(), &views) == 1,
                    "Vulkan framebuffer creation failed"
                );
                encoder.as_hal_mut::<Vulkan, _, _>(|hal| -> Result<()> {
                    let cmd = hal.context("Expected fresh Vulkan encoder")?.raw_handle();
                    xr_video_draw(
                        self.native.as_ptr(),
                        cmd,
                        &matrices,
                        stereo.map_or(-1, i32::from),
                        predicted_ns,
                    );
                    Ok(())
                })?;
            }
            self.submitted = true;
            Ok(true)
        })();
        if result.is_err() {
            self.controls.0.input.lock().unwrap().finished = Some(State::Failed(-1));
        }
        result
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        // A lost device has no further executing work.
        let _ = self.drain();
        unsafe { xr_video_close(self.native.as_ptr()) };
    }
}
