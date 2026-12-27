pub const PREVIEWS: usize = 10;
// Subsequent jobs start at 1, 4 and 7. A page change drops their results.
pub const BATCH: usize = 3;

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
