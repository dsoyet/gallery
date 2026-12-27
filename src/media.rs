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

pub use gallery::thumbnails::Picture;
unsafe extern "C" {
    fn quiet();
    fn video_header(path: *const c_char) -> i32;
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
                let pics = gallery::thumbnails::sample(path, key.1, frames, [width, height]);
                if pics.iter().any(Option::is_none) {
                    eprintln!("Cannot extract frame from {}", path.display());
                }
                for (offset, p) in pics.into_iter().enumerate() {
                    if proxy
                        .send_event(Event::Ready((key.0, key.1 + offset), p))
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
