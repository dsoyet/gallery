//! One read-only sidecar search per playback session. Only the presenting
//! thread owns the clock. The worker never publishes time-dependent results.
use std::{
    fs,
    io::{self, Read},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};

use unicode_normalization::UnicodeNormalization;

mod parse;
#[cfg(test)]
mod tests;

const MAX_BYTES: usize = 8 << 20;
const MAX_LINES: usize = 32;

/// All calls are made on the subtitle worker. List files directly under
/// dir (basenames only) and reject files larger than limit before reading.
pub trait Source: Send + 'static {
    fn list(&self, dir: &Path, cancel: &AtomicBool) -> io::Result<Vec<String>>;
    fn read(&self, path: &Path, limit: usize, cancel: &AtomicBool) -> io::Result<Vec<u8>>;
}

struct Local;

impl Source for Local {
    fn list(&self, dir: &Path, cancel: &AtomicBool) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        for entry in fs::read_dir(dir)?.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if let Ok(name) = entry.file_name().into_string()
                && format(&name).is_some()
                && entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                names.push(name);
            }
        }
        Ok(names)
    }

    fn read(&self, path: &Path, limit: usize, _: &AtomicBool) -> io::Result<Vec<u8>> {
        let file = fs::File::open(path)?;
        if file.metadata()?.len() > limit as u64 {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Line {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

struct Cue {
    start: i64,
    end: i64,
    lines: Vec<Line>,
}

struct Track {
    cues: Vec<Cue>,
    // Monotone even for overlapping captions.
    ends: Vec<i64>,
    visible: Vec<Line>,
    valid: std::ops::Range<i64>,
}

impl Track {
    fn new(mut cues: Vec<Cue>) -> Self {
        cues.sort_by_key(|cue| cue.start);
        let mut end = 0;
        let ends = cues
            .iter()
            .map(|cue| {
                end = end.max(cue.end);
                end
            })
            .collect();
        Self {
            cues,
            ends,
            visible: vec![],
            valid: 0..0,
        }
    }

    fn at(&mut self, pts: i64) -> &[Line] {
        if !self.valid.contains(&pts) {
            let first = self.ends.partition_point(|&end| end <= pts);
            let next = self.cues.partition_point(|cue| cue.start <= pts);
            let mut until = self.cues.get(next).map_or(i64::MAX, |cue| cue.start);
            self.visible.clear();
            for cue in &self.cues[first..next] {
                if pts < cue.end {
                    until = until.min(cue.end);
                    // Contain malformed or excessively overlapping sidecars
                    // before handing text to the host's layout engine.
                    if self.visible.len() + cue.lines.len() > MAX_LINES {
                        break;
                    }
                    self.visible.extend_from_slice(&cue.lines);
                }
            }
            self.valid = pts..until;
        }
        &self.visible
    }
}

/// Own with the media session. Drop on playback end or file switch to
/// cancel outstanding reads and discard all cues without waiting on I/O.
pub struct Subtitles {
    cancel: Arc<AtomicBool>,
    pending: Option<Receiver<Option<Track>>>,
    track: Option<Track>,
    generation: u64,
}

impl Subtitles {
    pub fn local(video: &Path) -> Self {
        Self::open(video, Local)
    }

    pub fn open(video: &Path, source: impl Source) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = cancel.clone();
        let video = video.to_owned();
        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("subtitles".into())
            .spawn(move || {
                let _ = tx.send(discover(&video, &source, &worker));
            });
        Self {
            cancel,
            pending: Some(rx),
            track: None,
            generation: 0,
        }
    }

    /// True after a successful search has been polled by at().
    pub fn loaded(&self) -> bool {
        self.track.is_some()
    }

    /// Use the actual presented PTS in microseconds from media start, even
    /// for sync frame previews. Generations are monotone; if stale frames
    /// have already been discarded by the decoder, pass zero throughout.
    pub fn at(&mut self, pts_us: i64, generation: u64) -> &[Line] {
        if generation < self.generation {
            return self.track.as_ref().map_or(&[], |t| t.visible.as_slice());
        }
        self.generation = generation;
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => self.track = result,
                Err(mpsc::TryRecvError::Empty) => return &[],
                Err(mpsc::TryRecvError::Disconnected) => (),
            }
            self.pending = None;
        }
        self.track.as_mut().map_or(&[], |track| track.at(pts_us))
    }
}

impl Drop for Subtitles {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Format {
    Srt,
    Ass,
    Ssa,
    Vtt,
}

fn format(name: &str) -> Option<Format> {
    match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "srt" => Some(Format::Srt),
        "ass" => Some(Format::Ass),
        "ssa" => Some(Format::Ssa),
        "vtt" => Some(Format::Vtt),
        _ => None,
    }
}

fn normalize(name: &str) -> String {
    name.nfc().flat_map(char::to_lowercase).collect()
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Rank {
    TranslationSimplified,
    Translation,
    TranslationTraditional,
    Simplified,
    Traditional,
    Unmarked,
}

fn rank(stem: &str, name: &str) -> Option<Rank> {
    let suffix = name.rsplit_once('.')?.0.strip_prefix(stem)?;
    let sep = ['.', '_', '-', ' '];
    if !suffix.is_empty() && !suffix.starts_with(sep) {
        return None;
    }
    let tokens: Vec<_> = suffix.split(sep).filter(|t| !t.is_empty()).collect();
    // "clip-2.chinese.srt" is a different segment of "clip.mp4".
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    if let Some(&first) = tokens.first()
        && (numeric(first)
            || ["part", "pt", "cd", "disc", "ep"]
                .into_iter()
                .any(|prefix| {
                    first.strip_prefix(prefix).is_some_and(numeric)
                        || (first == prefix && tokens.get(1).is_some_and(|n| numeric(n)))
                }))
    {
        return None;
    }
    let mut rank = Rank::Unmarked;
    let mut foreign = false;
    let mut translated = false;
    for (i, token) in tokens.iter().enumerate() {
        match *token {
            "chinese" => translated = true,
            "chs" => rank = Rank::Simplified,
            "cht" => rank = rank.min(Rank::Traditional),
            "zh" => match tokens.get(i + 1) {
                Some(&"hant" | &"tw") => rank = rank.min(Rank::Traditional),
                Some(&"hans" | &"cn") => rank = Rank::Simplified,
                _ => (),
            },
            "ja" | "jp" | "jpn" | "japanese" | "en" | "eng" | "english" | "ko" | "kor" => {
                foreign = true
            }
            _ => (),
        }
    }
    if translated {
        return Some(match rank {
            Rank::Simplified => Rank::TranslationSimplified,
            Rank::Traditional => Rank::TranslationTraditional,
            _ => Rank::Translation,
        });
    }
    (!foreign || rank != Rank::Unmarked).then_some(rank)
}

fn discover(video: &Path, source: &impl Source, cancel: &AtomicBool) -> Option<Track> {
    let stem = normalize(video.file_stem()?.to_str()?);
    let dir = video.parent()?;
    let mut candidates = Vec::new();
    for name in source.list(dir, cancel).ok()? {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if !name.contains(['/', '\\', '\0', ':'])
            && let Some(kind) = format(&name)
        {
            let key = normalize(&name);
            if let Some(rank) = rank(&stem, &key) {
                candidates.push((rank, kind, key, name));
            }
        }
    }
    candidates.sort_unstable();
    for (rank, kind, _, name) in candidates {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if let Ok(data) = source.read(&dir.join(name), MAX_BYTES, cancel)
            && data.len() <= MAX_BYTES
            && !cancel.load(Ordering::Relaxed)
            && let Some(text) = parse::decode(&data)
        {
            let cues = parse::cues(&text, kind);
            if !cues.is_empty() && (rank != Rank::Unmarked || chinese(&cues)) {
                return Some(Track::new(cues));
            }
        }
    }
    None
}

// Han alone is insufficient. Require several Chinese grammatical markers
// and reject kana, including half-width katakana, in untagged sidecars.
fn chinese(cues: &[Cue]) -> bool {
    let mut count = 0;
    for c in cues
        .iter()
        .flat_map(|cue| &cue.lines)
        .flat_map(|line| line.text.chars())
    {
        if matches!(c, '\u{3040}'..='\u{30ff}' | '\u{ff66}'..='\u{ff9f}') {
            return false;
        }
        if "你妳们們吗嗎这這么麼说說没沒让讓吧啊呢啦还還为為哪谁誰".contains(c)
        {
            count += 1;
        }
    }
    count >= 2
}
