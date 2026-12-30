use std::time::Duration;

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
