use super::Pressure;
use std::{
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use windows::Win32::{
    Graphics::Dxgi::*,
    System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
};

#[derive(Clone, Copy, Debug, Default)]
pub struct Memory {
    pub available: u64,
    pub local: Option<(u64, u64)>,
    pub nonlocal: Option<(u64, u64)>,
    sampled: bool,
}

impl Memory {
    fn query(adapter: Option<&IDXGIAdapter3>) -> Self {
        let query = |segment| {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            unsafe { adapter?.QueryVideoMemoryInfo(0, segment, &mut info) }.ok()?;
            (info.Budget != 0).then_some((info.Budget, info.CurrentUsage))
        };
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let available =
            unsafe { GlobalMemoryStatusEx(&mut status) }.map_or(0, |_| status.ullAvailPhys);
        Self {
            available,
            local: query(DXGI_MEMORY_SEGMENT_GROUP_LOCAL),
            nonlocal: query(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL),
            sampled: true,
        }
    }

    pub fn pressure(self, resident: u64, inflight: u64, retiring: u64, reserve: u64) -> Pressure {
        // A missing local segment after a query allows no expansion. A full
        // nonlocal segment also signals paging pressure, never extra VRAM.
        let low = self
            .nonlocal
            .is_some_and(|(budget, used)| used >= budget - budget / 10);
        Pressure {
            available: if self.sampled {
                self.available
            } else {
                u64::MAX
            },
            gpu: self.local.or(self.sampled.then_some((reserve, 0))),
            low,
            trim: 0,
            resident,
            inflight,
            retiring,
            reserve,
        }
    }
}

pub struct Monitor(Arc<Mutex<Memory>>);

impl Monitor {
    pub fn new(device: &wgpu::Device) -> Self {
        let shared = Arc::new(Mutex::new(Memory::default()));
        let output = Arc::downgrade(&shared);
        let device = device.clone();
        let worker = thread::Builder::new()
            .name("DXGI budget".into())
            .spawn(move || {
                // Match the exact rendering device even on a hybrid GPU system.
                let adapter = unsafe {
                    device.as_hal::<wgpu::hal::api::Dx12>().and_then(|hal| {
                        let luid = hal.raw_device().GetAdapterLuid();
                        CreateDXGIFactory1::<IDXGIFactory4>()
                            .ok()?
                            .EnumAdapterByLuid::<IDXGIAdapter3>(luid)
                            .ok()
                    })
                };
                drop(device);
                while let Some(shared) = output.upgrade() {
                    let sample = Memory::query(adapter.as_ref());
                    *shared.lock().unwrap() = sample;
                    drop(shared);
                    thread::sleep(Duration::from_millis(500));
                }
            });
        if worker.is_err() {
            shared.lock().unwrap().sampled = true;
        }
        Self(shared)
    }

    /// A frame never waits for DXGI or the sampling worker.
    pub fn latest(&self) -> Memory {
        self.0.try_lock().map(|m| *m).unwrap_or_default()
    }
}
