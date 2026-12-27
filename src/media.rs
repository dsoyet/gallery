use std::{
    ffi::{CString, c_char},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
};
use winit::event_loop::EventLoopProxy;
pub type Key = (usize, usize);
pub type Job = (Key, [u32; 2]);
pub enum Event {
    Stopped,
    #[cfg(feature = "bench")]
    Finish,
    Files(Arc<Vec<PathBuf>>, mpsc::Sender<Job>),
    Ready(Key, Option<Picture>),
}

#[repr(C)]
#[derive(Default)]
pub struct Picture {
    pixels: *mut u8,
    pub width: u32,
    pub height: u32,
    pub aspect: f32,
    pub angle: f32,
    pub times: [i64; 3],
    pub mirror: i32,
    pub projection: [f32; 2],
    pub pts: i64,
    pub eye: i32,
    pub audio_origin: i64,
    pub viewport: [u32; 2],
    pub target: [u32; 2],
    pub luma: [f32; 2],
}
// The FFmpeg allocation has a single owner and no references back into the decoder.
unsafe impl Send for Picture {}
impl Picture {
    pub fn stride(&self) -> u32 {
        self.width * if self.luma[0] > 0. { 1 } else { 4 }
    }
    pub fn bytes(&self) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(self.pixels, self.stride() as usize * self.height as usize)
        }
    }
}
impl Drop for Picture {
    fn drop(&mut self) {
        unsafe { release_pixels(self.pixels) }
    }
}
unsafe extern "C" {
    fn quiet();
    fn video_header(path: *const c_char) -> i32;
    fn extract(
        path: *const c_char,
        sample: i32,
        count: i32,
        frames: i32,
        width: u32,
        height: u32,
        out: *mut Picture,
    ) -> i32;
    fn release_pixels(p: *mut u8);
}
pub fn scan(
    dir: PathBuf,
    n: usize,
    frames: usize,
    viewport: [u32; 2],
    proxy: EventLoopProxy<Event>,
) {
    thread::spawn(move || {
        unsafe { quiet() };
        let mut files = vec![];
        match dir.read_dir() {
            Err(e) => eprintln!("{}: {e}", dir.display()),
            Ok(entries) => {
                for entry in entries {
                    let entry = match entry {
                        Ok(x) => x,
                        Err(e) => {
                            eprintln!("{e}");
                            continue;
                        }
                    };
                    let path = entry.path();
                    let ext = path
                        .extension()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_ascii_lowercase();

                    if !(entry.file_type().is_ok_and(|t| t.is_file())
                        || (cfg!(feature = "bench") && path.is_file()))
                    {
                        continue;
                    }
                    const VIDEO: &str = "mp4 m4v mov qt mkv webm avi divx flv f4v mpg mpeg mpeg2 mpe m2v m1v vob vro ts mts m2ts m2t trp wmv asf 3gp 3g2 3gpp ogv ogm ogg rm rmvb mxf dv h264 264 avc hevc h265 265 av1 ivf y4m nut nsv wtv dvr-ms mjpeg mjpg amv mod tod bink bik smk gxf mxg";
                    let known = VIDEO.split_ascii_whitespace().any(|e| e == ext);
                    if !known
                        && matches!(
                            ext.as_str(),
                            "srt" | "ass" | "vtt" | "subtrans" | "jpg" | "png" | "txt" | "nfo"
                        )
                    {
                        continue;
                    }
                    if known || unsafe { video_header(local_url(&path).as_ptr()) != 0 } {
                        files.push(path);
                    }
                }
            }
        }
        files.sort_unstable();
        let files = Arc::new(files);
        let tx = workers(files.clone(), frames, proxy.clone());
        let count = files.len().min(n * n);
        if proxy.send_event(Event::Files(files, tx.clone())).is_ok() {
            for i in 0..count {
                let _ = tx.send(((i, 0), crate::gpu::cell_rect(viewport, n, i).1));
            }
        }
    });
}
pub fn local_url(path: &std::path::Path) -> CString {
    CString::new(format!("file:{}", path.display())).unwrap()
}
fn workers(
    files: Arc<Vec<PathBuf>>,
    frames: usize,
    proxy: EventLoopProxy<Event>,
) -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    let rx = Arc::new(Mutex::new(rx));

    for _ in 0..super::WORKERS {
        let (rx, files, proxy) = (rx.clone(), files.clone(), proxy.clone());
        thread::spawn(move || {
            loop {
                let job = rx.lock().unwrap().recv();
                let Ok((key, [width, height])) = job else {
                    break;
                };
                let path = &files[key.0];
                let mut pics: [Picture; super::BATCH] = Default::default();
                let name = local_url(path);
                let count = if key.1 == 0 {
                    1
                } else {
                    pics.len().min(frames - key.1)
                };
                let ok = unsafe {
                    extract(
                        name.as_ptr(),
                        key.1 as i32,
                        count as i32,
                        frames as i32,
                        width,
                        height,
                        pics.as_mut_ptr(),
                    )
                } == count as i32;
                if !ok {
                    eprintln!("Cannot extract frame from {}", path.display());
                }
                for (offset, p) in pics.into_iter().take(count).enumerate() {
                    let valid = !p.pixels.is_null();
                    if proxy
                        .send_event(Event::Ready((key.0, key.1 + offset), valid.then_some(p)))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        });
    }
    tx
}
