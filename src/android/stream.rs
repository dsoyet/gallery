//! Media NDK random-access input. Both extractors can issue concurrent reads.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

pub trait ReadAt: Send + Sync + 'static {
    /// Fixed source length for this open handle.
    fn size(&self) -> u64;
    /// Return zero only at EOF. Honor cancellation and bound blocking I/O.
    fn read_at(
        &self,
        offset: u64,
        buffer: &mut [u8],
        cancel: &AtomicBool,
    ) -> std::io::Result<usize>;
}

type Ptr = *mut c_void;
unsafe extern "C" {
    fn xr_video_buffer(video: Ptr) -> bool;
    fn xr_audio_buffer(audio: Ptr) -> bool;
    fn AMediaDataSource_new() -> Ptr;
    fn AMediaDataSource_setUserdata(source: Ptr, user: Ptr);
    fn AMediaDataSource_setReadAt(
        source: Ptr,
        read: unsafe extern "C" fn(Ptr, i64, Ptr, usize) -> isize,
    );
    fn AMediaDataSource_setGetSize(source: Ptr, get: unsafe extern "C" fn(Ptr) -> isize);
    fn AMediaDataSource_setClose(source: Ptr, close: unsafe extern "C" fn(Ptr));
    fn AMediaDataSource_delete(source: Ptr);
}

struct ContextData {
    reader: Arc<dyn ReadAt>,
    size: isize,
    cancel: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}

pub(super) struct Source {
    ptr: NonNull<c_void>,
    // Stable callback address until the extractor is destroyed and source closed.
    data: Box<ContextData>,
}

impl Source {
    pub(super) fn new(
        reader: Arc<dyn ReadAt>,
        cancel: Arc<AtomicBool>,
        failed: Arc<AtomicBool>,
    ) -> Result<Self> {
        let size = reader.size().try_into()?;
        ensure!(size > 0, DecoderErrorKind::Read.error());
        let mut data = Box::new(ContextData {
            reader,
            size,
            cancel,
            failed,
        });
        unsafe {
            let ptr = NonNull::new(AMediaDataSource_new())
                .context(DecoderErrorKind::Resources.error())?;
            AMediaDataSource_setUserdata(ptr.as_ptr(), (&raw mut *data).cast());
            AMediaDataSource_setReadAt(ptr.as_ptr(), read);
            AMediaDataSource_setGetSize(ptr.as_ptr(), length);
            AMediaDataSource_setClose(ptr.as_ptr(), close);
            Ok(Self { ptr, data })
        }
    }

    pub(super) fn ptr(&self) -> Ptr {
        self.ptr.as_ptr()
    }

    pub(super) fn failed(&self) -> bool {
        self.data.failed.load(Ordering::Relaxed)
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe { AMediaDataSource_delete(self.ptr()) }
    }
}

unsafe extern "C" fn length(user: Ptr) -> isize {
    unsafe { (*user.cast::<ContextData>()).size }
}

// Cancellation is issued by the owner before joining extraction workers.
// Closing one extractor must not invalidate the other track or the Grid job.
unsafe extern "C" fn close(_: Ptr) {}

unsafe extern "C" fn read(user: Ptr, offset: i64, dst: Ptr, count: usize) -> isize {
    if count == 0 {
        return 0;
    }
    let data = unsafe { &*user.cast::<ContextData>() };
    if offset < 0
        || offset >= data.size as i64
        || dst.is_null()
        || data.cancel.load(Ordering::Relaxed)
    {
        return -1;
    }
    let len = count.min(data.size as usize - offset as usize);
    let buf = unsafe { std::slice::from_raw_parts_mut(dst.cast(), len) };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        data.reader.read_at(offset as u64, buf, &data.cancel)
    }));
    if let Ok(Ok(n)) = result
        && (1..=len).contains(&n)
    {
        return n as isize;
    }
    if !data.cancel.load(Ordering::Relaxed) {
        data.failed.store(true, Ordering::Relaxed);
    }
    -1
}

pub(super) struct Ready {
    pub native: NonNull<c_void>,
    pub audio: Ptr,
    pub duration: i64,
}

// The opener relinquishes exclusive use before sending Ready and waits for
// the XR owner's release before destruction. It retains the decoder lock.
unsafe impl Send for Ready {}

pub(super) struct Stream {
    ready: mpsc::Receiver<Result<Ready>>,
    _release: mpsc::Sender<()>,
    cancel: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}

/// Run on a dedicated JVM-attached worker. Holds the shared decoder slot
/// through playback, including cancellation and any asynchronous teardown.
pub struct StreamOpen {
    ready: mpsc::Sender<Result<Ready>>,
    release: mpsc::Receiver<()>,
    cancel: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    device: Device,
    size: [u32; 2],
}

impl Stream {
    pub(super) fn pair(device: &Device, size: [u32; 2]) -> (Self, StreamOpen) {
        let (send, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let cancel: Arc<AtomicBool> = Arc::default();
        let failed: Arc<AtomicBool> = Arc::default();
        (
            Self {
                ready,
                _release: release,
                cancel: cancel.clone(),
                failed: failed.clone(),
            },
            StreamOpen {
                ready: send,
                release: wait,
                cancel,
                failed,
                device: device.clone(),
                size,
            },
        )
    }

    pub(super) fn poll(&self, opening: bool) -> Result<Option<Ready>> {
        ensure!(
            !self.failed.load(Ordering::Relaxed),
            DecoderErrorKind::Read.error()
        );
        if opening {
            match self.ready.try_recv() {
                Ok(handles) => return handles.map(Some),
                Err(mpsc::TryRecvError::Empty) => (),
                Err(mpsc::TryRecvError::Disconnected) => {
                    anyhow::bail!(DecoderErrorKind::Read.error())
                }
            }
        }
        Ok(None)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl StreamOpen {
    pub fn cancelled(&self) -> &AtomicBool {
        &self.cancel
    }

    pub fn run(self, reader: Arc<dyn ReadAt>) -> Result<()> {
        let source = |reader| Source::new(reader, self.cancel.clone(), self.failed.clone());
        let video_input = source(reader.clone())?;
        let audio_input = source(reader)?;
        self.run_inputs(-1, 0, video_input.ptr(), audio_input.ptr())
    }

    /// Share a single local descriptor with the two independent extractors.
    /// Run on the same kind of attached worker as a custom input. Keep the
    /// fast fd path; never stage file data in a Rust buffer.
    pub fn run_local(self, path: &Path) -> Result<()> {
        let file = File::open(path).context(DecoderErrorKind::Read.error())?;
        let bytes = file
            .metadata()
            .context(DecoderErrorKind::Read.error())?
            .len()
            .try_into()?;
        self.run_inputs(
            file.as_raw_fd(),
            bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    }

    fn run_inputs(self, fd: i32, bytes: i64, video_input: Ptr, audio_input: Ptr) -> Result<()> {
        self.serve(fd, bytes, video_input, audio_input)
            .inspect_err(|error| {
                if let Some(detail) = error.downcast_ref::<DecoderError>() {
                    let _ = self
                        .ready
                        .send(Err(detail.or_message("Video stream initialization failed")));
                }
            })
    }

    fn serve(&self, fd: i32, bytes: i64, video_input: Ptr, audio_input: Ptr) -> Result<()> {
        let (raw, family) = vulkan(&self.device).context(DecoderErrorKind::Vulkan.error())?;
        #[cfg(feature = "thumbnails")]
        let _slot = thumbnail::reserve_decoder(|| self.cancelled().load(Ordering::Acquire))?;
        ensure!(!self.cancel.load(Ordering::Relaxed), "Cancelled");
        let [width, height] = self.size;
        let mut duration = 0;
        let mut rejected = DecoderError::default();
        unsafe {
            let native = NonNull::new(xr_video_open(
                raw,
                family,
                width,
                height,
                fd,
                bytes,
                video_input,
                &mut duration,
                &mut rejected,
            ))
            .ok_or_else(|| rejected.or_message("Video stream initialization failed"))?;
            let audio = if self.cancel.load(Ordering::Relaxed) {
                std::ptr::null_mut()
            } else {
                xr_audio_open(fd, bytes, audio_input)
            };
            // Only the asynchronous file path needs this here. Custom
            // sources already started their packet workers during open.
            if fd >= 0
                && !self.cancelled().load(Ordering::Acquire)
                && !(xr_video_buffer(native.as_ptr()) && xr_audio_buffer(audio))
            {
                xr_video_close(native.as_ptr(), audio);
                anyhow::bail!(DecoderErrorKind::Resources.error());
            }
            if self
                .ready
                .send(Ok(Ready {
                    native,
                    audio,
                    duration,
                }))
                .is_ok()
            {
                let _ = self.release.recv();
            }
            // Join the seek worker before destroying the audio it borrows.
            xr_video_close(native.as_ptr(), audio);
        }
        Ok(())
    }
}
