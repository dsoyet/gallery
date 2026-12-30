use std::time::Duration;

#[cfg(any(test, feature = "thumbnails"))]
pub fn interval(origin: i64, duration: i64, index: usize, frames: usize) -> std::ops::Range<i64> {
    let edge = |i: usize| {
        origin.saturating_add((i128::from(duration) * i as i128 / frames as i128) as i64)
    };
    edge(index)..edge(index + 1)
}

#[test]
fn original_timeline_keeps_the_last_three_slots_even_if_the_file_ends_early() {
    let slot = |i| interval(0, 819_285_133, i, 10);
    assert_eq!(slot(7), 573_499_593..655_428_106);
    assert!(slot(7).contains(&612_695_416));
    assert!(!slot(8).contains(&647_730_416));
    assert_eq!(slot(9).end, 819_285_133);
    assert_eq!(interval(10_000, 61, 9, 10), 10_054..10_061);
}

// Keep the requested target independent of the last decoded sync frame.
pub fn target(pending: i64, displayed: Option<i64>, duration: Option<Duration>, steps: i32) -> i64 {
    let end = duration.map_or(i64::MAX, |d| {
        d.as_micros().saturating_sub(1).min(i64::MAX as _) as i64
    });
    let base = if pending >= 0 {
        pending
    } else {
        displayed.unwrap_or(0)
    };
    base.saturating_add(i64::from(steps) * 60_000_000)
        .clamp(0, end)
}

#[test]
fn accumulated_steps_ignore_preview_pts_and_clamp_at_both_ends() {
    let seek = |pending, steps| {
        target(
            pending,
            Some(11_000_000),
            Some(Duration::from_secs(140)),
            steps,
        )
    };
    let first = seek(-1, 1);
    let second = seek(first, 1);
    assert_eq!(second, 131_000_000);
    assert_eq!(seek(second, -1), first);
    assert_eq!(seek(second, 1), 139_999_999);
    assert_eq!(seek(first, -2), 0);
    assert_eq!(target(i64::MAX, None, None, 1), i64::MAX);
}
