pub const PREVIEWS: usize = 10;
// Subsequent jobs start at 1, 4 and 7. A page change drops their results.
pub const BATCH: usize = 3;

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
