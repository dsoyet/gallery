//! Soft limits for all windows sharing one cache. The caller owns eviction.
use std::time::{Duration, Instant};
#[cfg(windows)]
mod dxgi;
#[cfg(windows)]
pub use dxgi::{Memory, Monitor};

#[derive(Clone, Copy, Default)]
pub struct Pressure {
    /// Currently available system memory, in bytes.
    pub available: u64,
    pub low: bool,
    /// Android onTrimMemory level since the previous sample, or zero.
    pub trim: i32,
    /// Device-local heap (budget, usage), if reported by the backend.
    pub gpu: Option<(u64, u64)>,
    pub resident: u64,
    pub inflight: u64,
    pub retiring: u64,
    /// Host's safety margin for playback, decoder and other resources.
    pub reserve: u64,
}

pub struct Budget {
    initial: u64,
    target: u64,
    grow_after: Option<Instant>,
    pressure: bool,
    notified: bool,
    reason: &'static str,
}

impl Budget {
    pub fn new(initial_bytes: u64) -> Self {
        Self {
            initial: initial_bytes,
            target: initial_bytes,
            grow_after: None,
            pressure: false,
            notified: false,
            reason: "initial",
        }
    }

    pub fn reason(&self) -> &'static str {
        self.reason
    }

    /// Total texture bytes. Count each allocation in just one stage.
    pub fn update(&mut self, now: Instant, input: Pressure) -> u64 {
        let used = input
            .resident
            .saturating_add(input.inflight)
            .saturating_add(input.retiring);
        let gpu = input
            .gpu
            .map_or(u64::MAX, |(budget, usage)| budget.saturating_sub(usage));
        let free = input.available.min(gpu);
        let reason = if input.low {
            "low_memory"
        } else if input.trim > 0 {
            "trim"
        } else if free < input.available {
            "gpu"
        } else {
            "memory"
        };
        // UI_HIDDEN (20) is a background notification, not a critical warning.
        let reclaim = if input.low || (input.trim >= 10 && input.trim != 20) {
            used.div_ceil(2)
        } else if input.trim > 0 {
            used.div_ceil(4)
        } else {
            0
        };
        self.adjust(now, used, free, input.reserve, reason, reclaim)
    }

    /// Total disk bytes, including queued writes. Pass the volume's usable free
    /// space before queued writes and the space to leave for other applications.
    pub fn disk(
        &mut self,
        now: Instant,
        available: u64,
        low: bool,
        stored: u64,
        pending: u64,
        reserve: u64,
    ) -> u64 {
        self.adjust(
            now,
            stored.saturating_add(pending),
            available,
            reserve.saturating_add(pending),
            if low { "low_storage" } else { "storage" },
            if low { stored.div_ceil(2) } else { 0 },
        )
    }

    fn adjust(
        &mut self,
        now: Instant,
        used: u64,
        free: u64,
        reserve: u64,
        reason: &'static str,
        reclaim: u64,
    ) -> u64 {
        // Existing allocations are already reflected in free space. Only charge
        // new demand against the remaining margin, leaving half for other users.
        let mut limit = used
            .saturating_add(free.saturating_sub(reserve) / 2)
            .saturating_sub(reserve.saturating_sub(free));
        // A notification can arrive during an unrelated headroom cooldown.
        // React to its leading edge without repeatedly halving a shrinking cache.
        if reclaim > 0 && !self.notified {
            limit = limit.min(used.saturating_sub(reclaim));
        }
        self.notified = reclaim > 0;
        if limit < self.target || free <= reserve || reclaim > 0 {
            self.target = self.target.min(limit);
            self.reason = reason;
            self.grow_after = Some(now + Duration::from_secs(5));
            self.pressure = true;
        } else if self.grow_after.is_none_or(|at| now >= at) {
            self.pressure = false;
            let recovering = self.target < self.initial;
            let step = self.target.max(self.initial).div_ceil(8);
            if recovering || used.saturating_add(step) >= self.target {
                // A previous process may have left more valid entries on disk
                // than the initial target. Preserve them when space permits.
                let next = if recovering {
                    self.target.saturating_add(step).min(self.initial)
                } else {
                    self.target.max(used).saturating_add(step)
                };
                if limit > self.target {
                    self.target = next.min(limit);
                    self.reason = if recovering { "recover" } else { "grow" };
                    self.grow_after = Some(now + Duration::from_secs(1));
                }
            }
        } else if !self.pressure && used > self.target && limit > used {
            // A burst of completed work can outrun the normal growth interval.
            self.target = used;
        }
        self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MIB: u64 = 1 << 20;

    #[test]
    fn grows_with_demand_and_counts_each_stage_once() {
        let now = Instant::now();
        let mut budget = Budget::new(512 * MIB);
        let mut input = Pressure {
            available: 8192 * MIB,
            reserve: 1024 * MIB,
            ..Default::default()
        };
        assert_eq!(budget.update(now, input), 512 * MIB);
        input.resident = 400 * MIB;
        input.inflight = 24 * MIB;
        input.retiring = 24 * MIB;
        assert_eq!(budget.update(now, input), 576 * MIB);
        input.resident = 700 * MIB;
        assert!(budget.update(now, input) >= 748 * MIB);
        input.gpu = Some((2048 * MIB, 1200 * MIB));
        assert_eq!(budget.update(now, input), (748 - 176) * MIB);
        assert_eq!(budget.reason(), "gpu");
        input.reserve = 1400 * MIB;
        assert_eq!(budget.update(now, input), (748 - 552) * MIB);
    }

    #[test]
    fn pressure_reclaims_once_and_recovery_waits_for_stable_readings() {
        let now = Instant::now();
        let mut budget = Budget::new(2048 * MIB);
        let mut input = Pressure {
            available: 512 * MIB,
            resident: 1600 * MIB,
            ..Default::default()
        };
        // Capacity alone has already started a cooldown before onTrimMemory.
        assert_eq!(budget.update(now, input), 1856 * MIB);
        input.trim = 15;
        assert_eq!(budget.update(now, input), 800 * MIB);
        input.resident = 800 * MIB;
        input.trim = 0;
        input.low = true;
        input.available = 8192 * MIB;
        assert_eq!(
            budget.update(now + Duration::from_secs(2), input),
            800 * MIB
        );
        input.low = false;
        assert_eq!(
            budget.update(now + Duration::from_secs(6), input),
            800 * MIB
        );
        let partial = budget.update(now + Duration::from_secs(7), input);
        assert!(partial > 800 * MIB && partial < 2048 * MIB);
        assert_eq!(budget.reason(), "recover");
    }

    #[test]
    fn disk_accounts_for_pending_writes_reserve_and_existing_large_caches() {
        let now = Instant::now();
        let gib = 1024 * MIB;
        for initial in [8, 16, 32] {
            let mut budget = Budget::new(initial * gib);
            assert!(budget.disk(now, 100 * gib, false, 40 * gib, 0, gib) > 40 * gib);
            assert_eq!(
                budget.disk(now, 2 * gib, false, 40 * gib, gib, 2 * gib),
                40 * gib
            );
            assert_eq!(
                budget.disk(now, 80 * gib, false, 39 * gib, 0, gib),
                40 * gib
            );
            let mut fresh = Budget::new(initial * gib);
            assert_eq!(fresh.disk(now, 80 * gib, true, 6 * gib, 0, gib), 3 * gib);
        }
    }
}
