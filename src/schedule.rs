pub mod budget;

pub const PREVIEWS: usize = 10;
// Subsequent jobs start at 1, 4 and 7. A page change drops their results.
pub const BATCH: usize = 3;

/// Permanent failures are cached for this version. Transient errors get
/// one delayed retry. Obsolete work is discarded by the owning scheduler.
#[derive(Clone, Copy, Default)]
pub enum Failure {
    #[default]
    Permanent,
    Transient,
}

impl Failure {
    pub fn retry_delay(self, retried: bool) -> Option<std::time::Duration> {
        (matches!(self, Self::Transient) && !retried).then_some(std::time::Duration::from_secs(1))
    }
}

pub fn batch_start(slot: usize) -> usize {
    if slot == 0 {
        0
    } else {
        1 + (slot - 1) / BATCH * BATCH
    }
}

pub fn batch_len(start: usize, frames: usize) -> usize {
    if start == 0 {
        1
    } else {
        BATCH.min(frames.saturating_sub(start))
    }
}

/// Shared ordering for Gallery and host grids. A lower rank is more urgent
/// to issue and more expensive to evict. A batch is an indivisible cache unit.
#[derive(Clone, Copy)]
pub struct Priority {
    current: usize,
    next: usize,
    backward: bool,
}

impl Priority {
    pub fn new(tick: usize, frames: usize, backward: bool) -> Self {
        Self {
            current: batch_start(tick),
            next: batch_start((tick + 1) % frames),
            backward,
        }
    }

    pub fn protected(self, slot: usize) -> bool {
        slot == 0 || [self.current, self.next].contains(&batch_start(slot))
    }

    pub fn rank(self, visible: &std::ops::Range<usize>, (index, slot): (usize, usize)) -> u8 {
        if visible.contains(&index) {
            match batch_start(slot) {
                0 => 0,
                f if f == self.current => 1,
                f if f == self.next => 2,
                _ => 5,
            }
        } else if slot == 0 {
            if (index < visible.start) == self.backward {
                3
            } else {
                4
            }
        } else {
            6
        }
    }

    pub fn order(
        self,
        jobs: &mut Vec<(usize, usize)>,
        visible: std::ops::Range<usize>,
        pressure: bool,
    ) {
        if pressure {
            jobs.retain(|&(_, slot)| self.protected(slot));
        }
        jobs.sort_by_key(|&k| self.rank(&visible, k));
    }
}

/// Estimate the full working set from resident covers before issuing more
/// dynamic batches. Callers account for their own render target formats.
pub fn pressure(covers: impl Iterator<Item = (u64, bool)>, frames: usize, budget: u64) -> bool {
    covers
        .map(|(bytes, visible)| bytes * if visible { frames as u64 } else { 1 })
        .sum::<u64>()
        > budget
}

// Match Android Feed.sampleUs and the Windows sparse sampler. Keep the
// actual decoded PTS separately, since a slice midpoint can fall between frames.
#[cfg(any(test, all(target_os = "android", feature = "android")))]
pub(crate) fn sample_us(duration: i64, index: usize, frames: usize) -> i64 {
    let slices = if frames == 1 { 8 } else { 2 * frames };
    (i128::from(duration.max(0)) * (2 * index + 1) as i128 / slices as i128) as i64
}

#[test]
fn sparse_sample_offsets() {
    assert_eq!(sample_us(20_000_000, 0, 1), 2_500_000);
    for i in 0..PREVIEWS {
        assert_eq!(
            sample_us(20_000_000, i, PREVIEWS),
            (1 + 2 * i as i64) * 1_000_000
        );
    }
    assert_eq!(sample_us(-1, 0, PREVIEWS), 0);
}

pub fn plan(pos: f32, size: usize, count: usize, frames: usize) -> Vec<(usize, usize)> {
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let mut keys = vec![];
    let mut page =
        |p: usize, f| keys.extend((p * size..((p + 1) * size).min(count)).map(|i| (i, f)));
    for p in lo..=hi {
        page(p, 0)
    }
    if hi == lo {
        page(hi + 1, 0);
        if lo > 0 {
            page(lo - 1, 0)
        }
        for f in (1..frames).step_by(BATCH) {
            page(lo, f);
        }
    }
    keys
}

#[test]
fn rotate_before_prefetch_and_preserve_both_batches_under_pressure() {
    assert!(Failure::Transient.retry_delay(false).is_some());
    assert!(Failure::Transient.retry_delay(true).is_none());
    assert!(Failure::Permanent.retry_delay(false).is_none());
    let order = Priority::new(3, PREVIEWS, true);
    let mut keys = plan(1., 1, 3, PREVIEWS);
    order.order(&mut keys, 1..2, false);
    assert_eq!(keys, [(1, 0), (1, 1), (1, 4), (0, 0), (2, 0), (1, 7)]);
    order.order(&mut keys, 1..2, true);
    assert_eq!(keys, [(1, 0), (1, 1), (1, 4), (0, 0), (2, 0)]);
    assert!(order.protected(6));
    assert!(!order.protected(7));
    assert!(pressure([(10, true), (10, false)].into_iter(), 10, 109));
    assert!(!pressure([(10, true), (10, false)].into_iter(), 10, 110));
}
