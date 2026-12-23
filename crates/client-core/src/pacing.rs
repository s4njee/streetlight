//! When to show each frame (GAME-8). For the lowest latency a frame shows as soon as it's there, so
//! what delays one frame shows as a stutter. For the smoothest motion each frame waits until as
//! long after its capture as the slowest of late ones took, and they show as evenly as the host
//! captured them.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pacing {
    #[default]
    Latency,
    Smooth,
}

/// Frames whose lateness is remembered: 2 to 4 s of play
const WINDOW: usize = 240;
/// The most a frame waits for a slower one, however bad the network
const MOST_US: i64 = 60_000;
/// How fast the wait shrinks once the network is steady again, per frame
const EASE_US: i64 = 100;

#[derive(Default)]
pub(crate) struct Pacer {
    /// The host's capture clock, unwrapped; only differences matter
    capture: i64,
    last: Option<u32>,
    late: VecDeque<i64>,
    delay: i64,
    shown: u64,
}

impl Pacer {
    /// When to show a frame that is decoded at `ready_us` here, in the same local time.
    pub(crate) fn due(&mut self, capture_us: u32, ready_us: u64) -> u64 {
        let step = self.last.replace(capture_us).map_or(0, |last| capture_us.wrapping_sub(last) as i32);
        self.capture += i64::from(step);
        let late = ready_us as i64 - self.capture;
        // Another clock, or a long pause: begin again.
        if step.unsigned_abs() > 2_000_000 || self.late.back().is_some_and(|last| (late - last).abs() > 1_000_000) { self.late.clear(); }
        if self.late.len() == WINDOW { self.late.pop_front(); }
        self.late.push_back(late);
        let mut sorted: Vec<_> = self.late.iter().copied().collect();
        sorted.sort_unstable();
        let wanted = sorted[(sorted.len() * 98).div_ceil(100) - 1].min(sorted[0] + MOST_US);
        self.delay = if self.late.len() == 1 || wanted > self.delay { wanted } else { wanted.max(self.delay - EASE_US) };
        // Never out of order, and never held past the longest wait.
        let due = (self.capture + self.delay).max(ready_us as i64) as u64;
        self.shown = due.max(self.shown.min(ready_us + MOST_US as u64));
        self.shown
    }
}

/// How evenly frames show: for each, how much the time since the one before it differs from the
/// time between their captures.
#[derive(Default)]
pub(crate) struct Judder {
    last: Option<(u32, u64)>,
    recent: VecDeque<u32>,
}

impl Judder {
    pub(crate) fn presented(&mut self, capture_us: u32, presented_us: u64) -> Option<u64> {
        let (capture, presented) = self.last.replace((capture_us, presented_us))?;
        let captured = capture_us.wrapping_sub(capture);
        // The same picture again, or a pause in what the host shows
        if captured == 0 || captured > 100_000 { return None; }
        let error = presented_us.checked_sub(presented)?.abs_diff(u64::from(captured));
        if self.recent.len() == 120 { self.recent.pop_front(); }
        self.recent.push_back(error.min(1_000_000) as u32);
        Some(error)
    }

    pub(crate) fn average_ms(&self) -> f32 {
        if self.recent.is_empty() { return 0.0; }
        self.recent.iter().sum::<u32>() as f32 / self.recent.len() as f32 / 1000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 60 fps whose frames take 4 ms, and some up to 12 ms more
    fn arrivals() -> impl Iterator<Item = (u32, u64)> {
        (0..600u32).map(|n| {
            let extra = [0, 3_000, 500, 12_000, 1_000, 7_000, 200][n as usize % 7];
            // The host's 32-bit clock wraps on the way.
            ((u32::MAX - 3_000_000).wrapping_add(n * 16_667), 50_000_000 + u64::from(n) * 16_667 + 4_000 + extra)
        })
    }

    #[test]
    fn smooth_frames_show_as_evenly_as_they_were_captured() {
        let (mut pacer, mut even, mut rough) = (Pacer::default(), Judder::default(), Judder::default());
        let mut waited = 0;
        for (n, (capture, ready)) in arrivals().enumerate() {
            let due = pacer.due(capture, ready);
            assert!(due >= ready);
            if n > 60 { even.presented(capture, due); rough.presented(capture, ready); waited = waited.max(due - ready); }
        }
        assert!(rough.average_ms() > 4.0, "{}", rough.average_ms());
        assert!(even.average_ms() < 0.1, "{}", even.average_ms());
        assert!(waited <= 12_100, "{waited}");
    }

    #[test]
    fn the_wait_shrinks_once_the_network_is_steady_and_is_never_long() {
        let mut pacer = Pacer::default();
        let mut at = |n: u32, took: u64| {
            let ready = 9_000_000 + u64::from(n) * 10_000 + took;
            pacer.due(n * 10_000, ready) - ready
        };
        for n in 0..100 { at(n, if n % 9 == 0 { 20_000 } else { 2_000 }); }
        assert!(at(100, 2_000) >= 17_000);
        for n in 101..700 { at(n, 2_000); }
        assert!(at(700, 2_000) < 1_000);
        // One frame half a second late holds the next ones no longer than the most.
        at(701, 500_000);
        for n in 702..760 { assert!(at(n, 2_000) <= 60_000); }
    }

    #[test]
    fn judder_leaves_out_repeats_and_pauses() {
        let mut judder = Judder::default();
        assert_eq!(judder.presented(0, 1_000), None);
        assert_eq!(judder.presented(10_000, 11_500), Some(500));
        assert_eq!(judder.presented(10_000, 21_500), None);
        assert_eq!(judder.presented(900_000, 911_500), None);
        assert_eq!(judder.average_ms(), 0.5);
    }
}
