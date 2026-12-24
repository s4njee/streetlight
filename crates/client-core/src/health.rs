//! How a stream does, for the person: the same numbers on every viewer, and what is wrong in plain
//! words (UX-3).
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::Stats;

/// What a problem has to show in, so it neither flickers nor outlasts its cause by much
const WINDOW: Duration = Duration::from_secs(8);
const EVERY: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Health {
    /// The overlay's lines, best shown in digits of equal width
    pub lines: Vec<String>,
    /// What is wrong and what helps, or nothing
    pub problem: Option<String>,
}

#[derive(Clone, Copy)]
struct Sample { at: Instant, packets: u64, frames: u64, lost: u64, repaired: u64, delivered: u64, decoded: u64, errors: u64, rtt_ms: f32 }

#[derive(Default)]
pub(crate) struct Tracker { samples: VecDeque<Sample> }

impl Tracker {
    pub fn reset(&mut self) { self.samples.clear(); }

    /// Call at least once a second or so while someone looks.
    pub fn note(&mut self, now: Instant, stats: &Stats) -> Health {
        let sample = Sample { at: now, packets: stats.packets, frames: stats.frames, lost: stats.frames_lost, repaired: stats.frames_recovered,
            delivered: stats.video_frames_delivered, decoded: stats.frames_decoded, errors: stats.decode_errors, rtt_ms: stats.rtt_ms };
        // A stream or a decoder that started over counts from zero.
        if self.samples.back().is_some_and(|last| sample.packets < last.packets || sample.delivered < last.delivered || sample.decoded < last.decoded
            || sample.lost < last.lost || sample.errors < last.errors) { self.samples.clear(); }
        while self.samples.front().is_some_and(|first| now.duration_since(first.at) > WINDOW) { self.samples.pop_front(); }
        if self.samples.back().is_none_or(|last| now.duration_since(last.at) >= EVERY) { self.samples.push_back(sample); }
        let first = *self.samples.front().unwrap_or(&sample);
        Health { lines: lines(stats, &first), problem: problem(&first, &sample, &self.samples).map(str::to_owned) }
    }
}

fn lines(stats: &Stats, first: &Sample) -> Vec<String> {
    let lost = stats.frames_lost.saturating_sub(first.lost);
    let share = lost as f32 * 100.0 / (stats.frames.saturating_sub(first.frames) + lost).max(1) as f32;
    let mut lines = vec![
        format!("{:.0} new pictures a second, {:.0} received", stats.capture_fps, stats.fps),
        format!("{:.1} Mbit/s", stats.mbps),
        if stats.network_latency_ms > 0.0 { format!("{:.0} ms round trip, {:.0} ms from capture to here", stats.rtt_ms, stats.network_latency_ms) }
            else { format!("{:.0} ms round trip", stats.rtt_ms) },
        format!("{share:.1}% lost now, {} lost and {} repaired in all", stats.frames_lost, stats.frames_recovered),
    ];
    if stats.decode_ms > 0.0 { lines.push(format!("{:.1} ms to decode", stats.decode_ms)); }
    if stats.decode_errors > 0 { lines.push(format!("{} not decoded", stats.decode_errors)); }
    lines
}

fn problem(first: &Sample, now: &Sample, samples: &VecDeque<Sample>) -> Option<&'static str> {
    // The host repeats a still picture once a second, so silence is not a still desktop.
    let heard = samples.iter().rev().take_while(|s| s.packets == now.packets).last().map_or(now.at, |s| s.at);
    if now.packets > 0 && now.at.duration_since(heard) >= Duration::from_secs(3) {
        return Some("Nothing arrives from the host. The network may be down, or the host asleep.");
    }
    if now.at.duration_since(first.at) < Duration::from_secs(2) { return None; }
    let frames = now.frames - first.frames.min(now.frames);
    let lost = now.lost - first.lost;
    if lost >= 2 && lost * 100 >= frames + lost {
        return Some("The network is dropping packets, so some pictures are skipped. Move closer to the Wi-Fi router, use a cable, or lower the bitrate.");
    }
    if now.errors > first.errors { return Some("This device can't decode some pictures. Try another codec."); }
    let (delivered, decoded) = (now.delivered - first.delivered, now.decoded - first.decoded);
    if decoded > 0 && delivered >= 30 && decoded * 10 < delivered * 9 {
        return Some("This device can't decode fast enough. Lower the resolution or the frame rate, or try another codec.");
    }
    let quietest = samples.iter().map(|s| s.rtt_ms).filter(|rtt| *rtt > 0.0).fold(f32::INFINITY, f32::min);
    if now.rtt_ms > 50.0 && now.rtt_ms > quietest * 3.0 {
        return Some("The network is getting congested, so the picture lags. Lower the bitrate.");
    }
    if now.rtt_ms > 120.0 { return Some("The host is far away on the network, so it answers late."); }
    if frames >= 30 && (now.repaired - first.repaired.min(now.repaired)) * 10 > frames {
        return Some("The network is dropping some packets. They are being repaired, so the picture holds for now.");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Six seconds at 60 fps, `change` applied each half second
    fn after(mut change: impl FnMut(&mut Stats, u32)) -> Health {
        let (start, mut tracker) = (Instant::now(), Tracker::default());
        let mut stats = Stats { rtt_ms: 4.0, ..Default::default() };
        let mut health = Health::default();
        for step in 0..12 {
            stats.packets += 300; stats.frames += 30; stats.video_frames_delivered += 30; stats.frames_decoded += 30;
            change(&mut stats, step);
            health = tracker.note(start + EVERY * step, &stats);
        }
        health
    }

    fn says(health: &Health, words: &str) -> bool { health.problem.as_deref().is_some_and(|p| p.contains(words)) }

    #[test]
    fn a_healthy_stream_has_numbers_and_no_problem() {
        let health = after(|_, _| {});
        assert_eq!(health.problem, None);
        assert!(health.lines.iter().any(|line| line == "4 ms round trip"), "{:?}", health.lines);
    }

    #[test]
    fn each_problem_is_named() {
        assert!(says(&after(|s, _| s.frames_lost += 1), "dropping packets, so"));
        assert!(says(&after(|s, _| s.frames_recovered += 6), "being repaired"));
        assert!(says(&after(|s, _| s.frames_decoded -= 10), "decode fast enough"));
        assert!(says(&after(|s, _| s.decode_errors += 1), "can't decode some"));
        assert!(says(&after(|s, step| if step > 8 { s.rtt_ms = 90.0 }), "congested"));
        assert!(says(&after(|s, _| s.rtt_ms = 180.0), "far away"));
        assert!(says(&after(|s, step| if step > 4 { s.packets -= 300 }), "Nothing arrives"));
    }

    #[test]
    fn old_trouble_a_viewer_without_counts_and_a_new_stream_are_no_problem() {
        assert_eq!(after(|s, step| if step == 0 { s.frames_lost = 40; s.decode_errors = 3; }).problem, None);
        assert_eq!(after(|s, _| s.frames_decoded = 0).problem, None);
        assert_eq!(after(|s, step| if step == 10 { *s = Stats::default() }).problem, None);
    }
}
