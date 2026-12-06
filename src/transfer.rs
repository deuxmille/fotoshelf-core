//! Shared throughput (EMA bytes/sec) and ETA estimation helpers for live transfer UIs.

use std::time::Instant;

/// Exponentially smoothed byte throughput tracker (alpha = 0.30).
#[derive(Debug, Clone)]
pub struct SpeedTracker {
    started_at: Instant,
    last_sample_at: Instant,
    last_bytes: u64,
    ema_bps: Option<f64>,
    alpha: f64,
}

impl Default for SpeedTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeedTracker {
    pub fn new() -> Self {
        Self::with_start(Instant::now())
    }

    pub fn with_start(now: Instant) -> Self {
        Self {
            started_at: now,
            last_sample_at: now,
            last_bytes: 0,
            ema_bps: None,
            alpha: 0.30,
        }
    }

    pub fn sample_at(&mut self, now: Instant, total_bytes_done: u64) -> Option<f64> {
        let dt = now
            .saturating_duration_since(self.last_sample_at)
            .as_secs_f64();
        if dt >= 0.20 {
            let delta = total_bytes_done.saturating_sub(self.last_bytes);
            let inst = delta as f64 / dt;
            self.last_sample_at = now;
            self.last_bytes = total_bytes_done;
            self.ema_bps = match self.ema_bps {
                Some(prev) => Some(self.alpha * inst + (1.0 - self.alpha) * prev),
                None if delta > 0 => Some(inst),
                None => None,
            };
            return self.ema_bps;
        }

        if self.ema_bps.is_none() && total_bytes_done > 0 {
            let elapsed = now.saturating_duration_since(self.started_at).as_secs_f64();
            if elapsed >= 0.15 {
                return Some(total_bytes_done as f64 / elapsed);
            }
        }
        self.ema_bps
    }
}

/// Estimates remaining seconds from remaining bytes and smoothed throughput.
/// Returns `None` when byte total is unknown, speed is stagnant (`< 1 KB/s`), or ETA exceeds 7 days.
pub fn estimate_eta_secs(
    bytes_done: u64,
    bytes_total: u64,
    speed_bps: Option<f64>,
) -> Option<u64> {
    if bytes_total == 0 {
        return None;
    }
    if bytes_done >= bytes_total {
        return Some(0);
    }
    let speed = speed_bps?;
    if !speed.is_finite() || speed < 1024.0 {
        return None;
    }
    let secs = ((bytes_total - bytes_done) as f64 / speed).ceil();
    if !secs.is_finite() || secs > (7 * 86_400) as f64 {
        return None;
    }
    Some(secs.max(0.0) as u64)
}

/// Fallback ETA based on completed item count when byte total is unavailable.
pub fn estimate_item_eta_secs(elapsed_secs: f64, done: usize, total: usize) -> Option<u64> {
    if done == 0 || total <= done || elapsed_secs < 0.5 || !elapsed_secs.is_finite() {
        return None;
    }
    let secs = ((elapsed_secs / done as f64) * (total - done) as f64).ceil();
    if !secs.is_finite() || secs > (7 * 86_400) as f64 {
        return None;
    }
    Some(secs.max(0.0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn speed_tracker_smooths_throughput_and_decays_on_stall() {
        let t0 = Instant::now();
        let mut tracker = SpeedTracker::with_start(t0);
        assert_eq!(tracker.sample_at(t0, 0), None);

        // First sample after 1s at 10 MB/s -> initializes EMA directly to ~10 MB/s
        let t1 = t0 + Duration::from_secs(1);
        let s1 = tracker.sample_at(t1, 10_000_000).unwrap();
        assert!((s1 - 10_000_000.0).abs() < 100.0);

        // Second sample after 1s at 20 MB/s -> 0.3*20 + 0.7*10 = 13 MB/s
        let t2 = t1 + Duration::from_secs(1);
        let s2 = tracker.sample_at(t2, 30_000_000).unwrap();
        assert!((s2 - 13_000_000.0).abs() < 100.0);

        // Stall (0 bytes in 2s) -> 0.3*0 + 0.7*13 = 9.1 MB/s
        let t3 = t2 + Duration::from_secs(2);
        let s3 = tracker.sample_at(t3, 30_000_000).unwrap();
        assert!((s3 - 9_100_000.0).abs() < 100.0);
    }

    #[test]
    fn estimate_eta_handles_normal_stall_and_completion() {
        assert_eq!(estimate_eta_secs(0, 0, Some(1_000_000.0)), None);
        assert_eq!(estimate_eta_secs(500, 500, Some(1_000_000.0)), Some(0));
        assert_eq!(estimate_eta_secs(600, 500, None), Some(0));
        assert_eq!(estimate_eta_secs(10_000_000, 50_000_000, Some(2_000_000.0)), Some(20));
        assert_eq!(estimate_eta_secs(100, 10_000, Some(500.0)), None);
        assert_eq!(estimate_eta_secs(100, 10_000, None), None);
    }

    #[test]
    fn estimate_item_eta_fallback_works_accurately() {
        assert_eq!(estimate_item_eta_secs(0.2, 1, 10), None);
        assert_eq!(estimate_item_eta_secs(10.0, 0, 10), None);
        assert_eq!(estimate_item_eta_secs(10.0, 10, 10), None);
        assert_eq!(estimate_item_eta_secs(10.0, 2, 10), Some(40));
    }
}
