#[unsafe(no_mangle)]
pub extern "system" fn Java_local_gallery_Gallery_target(
    _: usize,
    _: usize,
    position: i32,
    direction: i32,
    duration: i32,
) -> i32 {
    (position.saturating_add(direction * 60_000)).clamp(0, (duration - 1).max(0))
}

#[cfg(target_os = "android")]
mod vk {
    use std::ffi::c_void;
    type Ptr = *mut c_void;
    unsafe extern "C" {
        fn video_open(env: Ptr, surface: Ptr, bench: i32) -> Ptr;
        fn video_draw(env: Ptr, state: Ptr, buffer: Ptr, params: *const f32) -> i32;
        fn video_close(state: Ptr);
    }

    #[unsafe(no_mangle)]
    unsafe extern "system" fn Java_local_gallery_Vulkan_open(
        env: Ptr,
        _: Ptr,
        surface: Ptr,
        bench: u8,
    ) -> i64 {
        unsafe { video_open(env, surface, bench.into()) as i64 }
    }
    #[unsafe(no_mangle)]
    unsafe extern "system" fn Java_local_gallery_Vulkan_close(_: Ptr, _: Ptr, state: i64) {
        unsafe { video_close(state as Ptr) }
    }
    #[unsafe(no_mangle)]
    unsafe extern "system" fn Java_local_gallery_Vulkan_draw(
        env: Ptr,
        _: Ptr,
        state: i64,
        buffer: Ptr,
        aspect: f32,
        yaw: f32,
        pitch: f32,
        fov: f32,
        eye: f32,
    ) -> i32 {
        let params = [aspect.min(1.), (1. / aspect).min(1.), yaw, pitch, fov, eye];
        unsafe { video_draw(env, state as Ptr, buffer, params.as_ptr()) }
    }
}

#[test]
fn seek_clamps_to_stream() {
    assert_eq!(Java_local_gallery_Gallery_target(0, 0, 100, -1, 1000), 0);
    assert_eq!(Java_local_gallery_Gallery_target(0, 0, 100, 1, 1000), 999);
    assert_eq!(
        Java_local_gallery_Gallery_target(0, 0, 100, 1, 120000),
        60100
    );
}
