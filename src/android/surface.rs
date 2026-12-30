//! wgpu owns the Surface, including acquisition, initialization and presentation.
//! A raw pass borrows the acquired image between wgpu submissions.
use super::*;
use wgpu::{Adapter, DeviceDescriptor, Queue, Texture, TextureFormat};

unsafe extern "C" {
    pub(super) fn xr_video_pass(video: *mut c_void, format: vk::Format) -> i32;
    fn xr_surface_release(video: *mut c_void);
    fn xr_surface_target(video: *mut c_void, view: vk::ImageView, width: u32, height: u32) -> i32;
    fn xr_surface_draw(
        video: *mut c_void,
        cmd: vk::CommandBuffer,
        camera: *const f32,
        flat: *const f32,
        predicted_ns: i64,
        gpu_us: i64,
    ) -> f32;
    fn xr_monotonic_ns() -> i64;
}

/// Request a single device with Android hardware-buffer import enabled. Use
/// an adapter selected for the application's Vulkan surface. On failure the
/// host may still request a normal device for non-video previews.
pub fn request_device(adapter: &Adapter, desc: &DeviceDescriptor<'_>) -> Result<(Device, Queue)> {
    let extensions = [
        ash::android::external_memory_android_hardware_buffer::NAME,
        ash::ext::queue_family_foreign::NAME,
    ];
    ensure!(
        adapter.features().contains(desc.required_features),
        "Unsupported device features"
    );
    ensure!(
        desc.required_limits.check_limits(&adapter.limits()),
        "Unsupported device limits"
    );
    // The feature chain and extension lists remain valid until vkCreateDevice
    // returns. wgpu-hal 31.0.1 does not chain the core Vulkan 1.1 YCbCr feature.
    let open = unsafe {
        let hal = adapter
            .as_hal::<Vulkan>()
            .context("Expected Vulkan adapter")?;
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        ensure!(
            instance
                .get_physical_device_properties(physical)
                .api_version
                >= vk::API_VERSION_1_1,
            "Android video needs Vulkan 1.1"
        );
        let available = instance.enumerate_device_extension_properties(physical)?;
        for extension in extensions {
            ensure!(
                available
                    .iter()
                    .any(|p| p.extension_name_as_c_str() == Ok(extension)),
                "Missing {extension:?}"
            );
        }
        let mut conversion = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
        instance.get_physical_device_features2(
            physical,
            &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut conversion),
        );
        ensure!(
            conversion.sampler_ycbcr_conversion != 0,
            "Missing samplerYcbcrConversion"
        );
        hal.open_with_callback(
            desc.required_features,
            &desc.required_limits,
            &desc.memory_hints,
            Some(Box::new(|args| {
                for extension in extensions {
                    if !args.extensions.contains(&extension) {
                        args.extensions.push(extension);
                    }
                }
                *args.create_info = args.create_info.push_next(&mut conversion);
            })),
        )?
    };
    // Same adapter and descriptor as the HAL open above. Transfer ownership once.
    Ok(unsafe { adapter.create_device_from_hal(open, desc)? })
}

impl Video {
    /// Wait for submitted work and detach all references to the current
    /// surface. Retain the decoder and its most recent acquired image.
    pub fn detach_surface(&mut self) -> Result<()> {
        self.drain()?;
        if self.surface_view.is_some() {
            unsafe { xr_surface_release(self.native) };
            self.surface_view = None;
        }
        Ok(())
    }

    /// Stop the audio clock for an Android lifecycle suspension without
    /// changing the user's pause state. Resume on the next draw.
    pub fn suspend(&mut self) -> Result<()> {
        self.detach_surface()?;
        // A pending seek owns the audio handle and has already requested a
        // hold. Only step() can restart it after that generation settles.
        if self.seek < 0 {
            if let Some(clock) = &mut self.clock {
                unsafe { xr_audio_step(self.audio, 1, clock) };
            }
            self.last_display = None;
        }
        Ok(())
    }

    /// Draw a flat video or a VR180 left-eye view (yaw right, pitch up in
    /// radians). On true, the host may submit overlays before presenting.
    ///
    /// # Safety
    /// Supply a newly acquired Vulkan Surface image from this device, and
    /// the same queue. Do not use or present it concurrently. Call
    /// detach_surface or drop this player before reconfiguration/destruction.
    pub unsafe fn draw_surface(
        &mut self,
        texture: &Texture,
        queue: &Queue,
        camera: Option<[f32; 2]>,
    ) -> Result<bool> {
        let camera = camera.map(|[yaw, pitch]| [yaw, pitch, 1.465]);
        // Same target and exclusive ownership as the transformed entry point.
        unsafe { self.draw_surface_view(texture, queue, camera, [1., 0., 0.]) }
            .map(|aspect| aspect.is_some())
    }

    /// Keep stepping pending seeks and stops even when the displayed frame is paused.
    pub fn needs_surface_frame(&self) -> bool {
        let input = self.controls.0.input.lock().unwrap();
        input.mode != 1 || input.pending.is_some() || self.seek >= 0 || self.presented.is_none()
    }

    /// Draw one retained video image with either yaw, pitch and vertical FOV
    /// in radians or a flat zoom plus right/down offsets in half-screen units.
    /// Returns the displayed aspect after sample-aspect and rotation correction.
    ///
    /// # Safety
    /// The device, exclusive image and submission rules of [Self::draw_surface] apply.
    pub unsafe fn draw_surface_view(
        &mut self,
        texture: &Texture,
        queue: &Queue,
        camera: Option<[f32; 3]>,
        flat: [f32; 3],
    ) -> Result<Option<f32>> {
        let result = (|| -> Result<Option<f32>> {
            let format = match texture.format() {
                TextureFormat::Rgba8UnormSrgb => vk::Format::R8G8B8A8_SRGB,
                TextureFormat::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
                TextureFormat::Bgra8UnormSrgb => vk::Format::B8G8R8A8_SRGB,
                TextureFormat::Bgra8Unorm => vk::Format::B8G8R8A8_UNORM,
                other => {
                    return Err(
                        anyhow::anyhow!("Unsupported Android Surface format {other:?}")
                            .context(DecoderErrorKind::Vulkan.error()),
                    );
                }
            };
            let before = Instant::now();
            self.drain()?;
            let gpu_us = before.elapsed().as_micros() as i64;
            let predicted_ns = unsafe { xr_monotonic_ns() };
            if !self.step(predicted_ns, format)? {
                return Ok(None);
            }
            let view = texture.create_view(&Default::default());
            // wgpu-core 31 finalizes each command buffer's Surface image in
            // PRESENT_SRC_KHR. The first pass registers the acquire semaphore,
            // initializes the image and keeps it alive. The raw pass returns it
            // to that exact same layout for subsequent overlays or presentation.
            let mut init = self.device.create_command_encoder(&Default::default());
            init.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let mut draw = self.device.create_command_encoder(&Default::default());
            let mut aspect = 0.;
            unsafe {
                let target = view
                    .as_hal::<Vulkan>()
                    .context("Expected Vulkan Surface image")?
                    .raw_handle();
                ensure!(
                    xr_surface_target(self.native, target, texture.width(), texture.height()) == 1,
                    xr_video_error(self.native)
                );
                self.surface_view = Some(view);
                draw.as_hal_mut::<Vulkan, _, _>(|hal| -> Result<()> {
                    let cmd = hal.context("Expected Vulkan encoder")?.raw_handle();
                    aspect = xr_surface_draw(
                        self.native,
                        cmd,
                        camera.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                        flat.as_ptr(),
                        predicted_ns,
                        gpu_us,
                    );
                    Ok(())
                })?;
            }
            queue
                .submit([init.finish(), draw.finish()])
                .context("Surface submission failed")
                .context(DecoderErrorKind::Vulkan.error())?;
            self.submitted = true;
            if self.seek < 0 {
                unsafe { xr_audio_present(self.audio, self.position.unwrap(), predicted_ns) };
                // A silent clip uses display deltas. Do not advance it by the
                // time spent waiting for input while the Surface was paused.
                if self.state() == State::Paused {
                    self.last_display = None;
                }
            }
            Ok(Some(aspect))
        })();
        if result.is_err() {
            self.presented = None;
            self.controls.0.input.lock().unwrap().finished = Some(State::Failed(-1));
        }
        result
    }
}
