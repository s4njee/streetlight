//! Conservative, bounded bitrate control from cumulative client feedback.
//!
//! Two signals, treated differently:
//!
//! - **Loss** (frames lost, IDR requests, or more than 2 % of frames rebuilt
//!   by FEC): the link is dropping packets. Two bad one-second windows in a
//!   row cut 15 %, down to a fifth of the request.
//! - **Queueing delay** (RTT at least double the recent baseline and 15 ms
//!   above it): buffers are filling. Three bad windows in a row cut 10 %,
//!   but never below half the request. The baseline is the lowest RTT of
//!   the last 10–20 s, not of the whole stream: on Wi-Fi the RTT wanders
//!   between 5 and 15 ms with no congestion at all, and an iPad stream at
//!   2732×2048 was once cut from 30 to 8 Mbit/s with no frame lost because a
//!   5 ms floor made 14 ms look like congestion.
//!
//! Clean windows for 3 s raise the rate 10 % at a time, up to the request.
//!
//! [`Link`] chooses how the packets go out at that rate: how much repair data, and how fast.
use std::time::{Duration, Instant};
use streetlight_proto::control::Feedback;

/// How long each half of the RTT baseline's window lasts
const RTT_BUCKET: Duration = Duration::from_secs(10);
/// Queueing delay that counts as congestion, on top of doubling the baseline
const RTT_QUEUE_US: u32 = 15_000;

pub struct Controller {
    ceiling: u32,
    initial_ceiling: u32,
    current: u32,
    previous: Option<Feedback>,
    window_start: Instant,
    last_change: Instant,
    clean_since: Instant,
    lost: u32,
    recovered: u32,
    frames: u32,
    idrs: u32,
    /// Consecutive windows with loss, and with queueing delay
    loss_windows: u8,
    delay_windows: u8,
    /// Lowest RTT in the previous and the current bucket (0: none yet)
    rtt_min_prev: u32,
    rtt_min_cur: u32,
    rtt_bucket_start: Instant,
    rtt_rising: bool,
}

impl Controller {
    pub fn new(ceiling: u32, now: Instant) -> Self {
        Self {
            ceiling,
            initial_ceiling: ceiling,
            current: ceiling,
            previous: None,
            window_start: now,
            last_change: now,
            clean_since: now,
            lost: 0,
            recovered: 0,
            frames: 0,
            idrs: 0,
            loss_windows: 0,
            delay_windows: 0,
            rtt_min_prev: 0,
            rtt_min_cur: 0,
            rtt_bucket_start: now,
            rtt_rising: false,
        }
    }

    /// Like [`Self::new`], beginning at `start` and rising to `ceiling` as the network allows.
    pub fn starting_at(ceiling: u32, start: u32, now: Instant) -> Self {
        Self { current: start.min(ceiling), ..Self::new(ceiling, now) }
    }

    pub fn set(&mut self, kbps: u32, now: Instant) -> u32 {
        self.ceiling = kbps.clamp(1_000, self.initial_ceiling.max(1_000));
        self.current = self.ceiling;
        self.last_change = now;
        self.clean_since = now;
        self.current
    }

    /// Apply a live ceiling. A lower ceiling takes effect immediately; a higher one
    /// leaves the current rate in place so clean feedback can prove the extra capacity.
    pub fn set_ceiling(&mut self, kbps: u32, now: Instant) -> u32 {
        self.ceiling = kbps;
        if self.current > kbps {
            self.current = kbps;
            self.last_change = now;
            self.clean_since = now;
        }
        self.current
    }

    /// The lowest rate loss can take it to
    fn floor(&self) -> u32 {
        (self.ceiling / 5).max(1000).min(self.ceiling)
    }

    /// The lowest rate delay alone can take it to
    fn delay_floor(&self) -> u32 {
        (self.ceiling / 2).max(self.floor())
    }

    /// The lowest RTT of the last 10–20 s
    fn rtt_base(&self) -> u32 {
        match (self.rtt_min_prev, self.rtt_min_cur) {
            (0, c) => c,
            (p, 0) => p,
            (p, c) => p.min(c),
        }
    }

    fn observe_rtt(&mut self, rtt: u32, now: Instant) {
        if rtt == 0 {
            return;
        }
        if now.duration_since(self.rtt_bucket_start) >= RTT_BUCKET {
            self.rtt_min_prev = self.rtt_min_cur;
            self.rtt_min_cur = 0;
            self.rtt_bucket_start = now;
        }
        let base = self.rtt_base();
        if base != 0 && rtt > base.saturating_mul(2) && rtt > base.saturating_add(RTT_QUEUE_US) {
            self.rtt_rising = true;
        }
        self.rtt_min_cur = if self.rtt_min_cur == 0 { rtt } else { self.rtt_min_cur.min(rtt) };
    }

    pub fn observe(&mut self, fb: Feedback, now: Instant) -> Option<u32> {
        let old = self.previous.replace(fb.clone())?;
        // Stream counters may restart; never treat a reset as billions of losses.
        if fb.frames_lost < old.frames_lost
            || fb.frames_recovered < old.frames_recovered
            || fb.idr_requests < old.idr_requests
        {
            self.reset_window(now);
            return None;
        }
        self.lost = self.lost.saturating_add(fb.frames_lost - old.frames_lost);
        self.recovered = self
            .recovered
            .saturating_add(fb.frames_recovered - old.frames_recovered);
        self.idrs = self.idrs.saturating_add(fb.idr_requests - old.idr_requests);
        self.frames = self
            .frames
            .saturating_add(fb.last_frame.wrapping_sub(old.last_frame).min(1000));
        self.observe_rtt(fb.rtt_us, now);
        if now.duration_since(self.window_start) < Duration::from_secs(1) {
            return None;
        }
        let active = self.frames != 0 || self.lost != 0;
        let lossy = active && (self.lost != 0 || self.idrs != 0 || self.recovered > (self.frames / 50).max(2));
        let delayed = active && self.rtt_rising;
        self.loss_windows = if lossy { self.loss_windows.saturating_add(1) } else { 0 };
        self.delay_windows = if delayed { self.delay_windows.saturating_add(1) } else { 0 };
        if lossy || delayed || !active {
            self.clean_since = now;
        }
        let settled = now.duration_since(self.last_change) >= Duration::from_secs(2);
        let next = if self.loss_windows >= 2 && settled {
            ((self.current as u64 * 85 / 100) as u32).max(self.floor())
        } else if self.delay_windows >= 3 && settled && self.current > self.delay_floor() {
            ((self.current as u64 * 90 / 100) as u32).max(self.delay_floor())
        } else if active
            && !lossy
            && !delayed
            && now.duration_since(self.clean_since) >= Duration::from_secs(3)
            && now.duration_since(self.last_change) >= Duration::from_secs(3)
        {
            (self.current as u64 + (self.current / 10).max(1) as u64).min(self.ceiling as u64) as u32
        } else {
            self.current
        };
        self.reset_window(now);
        if next == self.current {
            None
        } else {
            self.current = next;
            self.last_change = now;
            self.clean_since = now;
            Some(next)
        }
    }

    fn reset_window(&mut self, now: Instant) {
        self.window_start = now;
        self.lost = 0;
        self.recovered = 0;
        self.frames = 0;
        self.idrs = 0;
        self.rtt_rising = false;
    }
}

/// How long a link must be clean before it gets less repair data
const FEC_CLEAN: Duration = Duration::from_secs(10);
/// How long before looser pacing is tried again, at first and at most
const PACE_CLEAN: Duration = Duration::from_secs(30);
const PACE_CLEAN_MAX: Duration = Duration::from_secs(600);
/// The repair share stays within these, in percent
const FEC_RANGE: (u16, u16) = (10, 50);
/// Pacing, loosest first: how many times the stream's own rate a frame's packets go out at. Zero
/// sends them all at once.
const PACES: [u32; 4] = [0, 12, 8, 5];
/// A round trip a wired network stays under and Wi-Fi rarely does
const WIRED_RTT: Duration = Duration::from_millis(2);

/// Automatic pacing and repair (VIDEO-2, VIDEO-3).
///
/// A frame sent as one burst arrives soonest, and a wired network takes it. Wi-Fi drops the end of
/// a long burst, so there the packets start out spread, and are spread further when some are lost.
///
/// Repair data grows by half when a frame is lost, and shrinks while nothing is. It comes out of
/// the stream's rate: [`Self::encoder_kbps`] gives the encoder less when there is more of it.
pub struct Link {
    /// The repair share the viewer asked for, which its bitrate comes on top of
    asked: u16,
    fec: u16,
    /// Where in [`PACES`]
    pace: usize,
    previous: Option<Feedback>,
    window_start: Instant,
    last_bad: Instant,
    /// When a frame last couldn't be repaired
    last_lost: Instant,
    fec_changed: Instant,
    pace_changed: Instant,
    /// The last change of pace was to a looser one
    loosened: bool,
    pace_clean: Duration,
}

impl Link {
    pub fn new(asked_fec: u16, rtt: Duration, now: Instant) -> Self {
        Self { asked: asked_fec.min(100), fec: asked_fec.clamp(FEC_RANGE.0, FEC_RANGE.1), pace: if rtt < WIRED_RTT { 0 } else { 2 },
            previous: None, window_start: now, last_bad: now, last_lost: now, fec_changed: now, pace_changed: now,
            loosened: false, pace_clean: PACE_CLEAN }
    }

    /// Whether the viewer's report changed either.
    pub fn observe(&mut self, fb: &Feedback, now: Instant) -> bool {
        let Some(old) = &self.previous else { self.previous = Some(fb.clone()); self.window_start = now; return false };
        if now.duration_since(self.window_start) < Duration::from_secs(1) { return false; }
        let frames = fb.last_frame.wrapping_sub(old.last_frame).min(1000);
        // The viewer's counts start over with a new stream.
        let lost = fb.frames_lost.checked_sub(old.frames_lost);
        let repaired = fb.frames_recovered.checked_sub(old.frames_recovered);
        self.previous = Some(fb.clone());
        self.window_start = now;
        let (Some(lost), Some(repaired)) = (lost, repaired) else { return false };
        let before = (self.fec, self.pace);
        let bad = lost > 0 || repaired > (frames / 20).max(2);
        if bad { self.last_bad = now; }
        if lost > 0 {
            self.last_lost = now;
            self.fec = (self.fec * 3 / 2).next_multiple_of(5).min(FEC_RANGE.1);
            self.fec_changed = now;
        } else if self.fec > FEC_RANGE.0 && !bad && now.duration_since(self.last_bad.max(self.fec_changed)) >= FEC_CLEAN {
            self.fec = (self.fec - 5).max(FEC_RANGE.0);
            self.fec_changed = now;
        }
        let since = now.duration_since(self.pace_changed);
        if bad && self.pace + 1 < PACES.len() && since >= Duration::from_secs(2) {
            // Looser pacing that soon brings loss back is left alone for longer each time.
            if self.loosened && since < Duration::from_secs(10) { self.pace_clean = (self.pace_clean * 2).min(PACE_CLEAN_MAX); }
            (self.pace, self.loosened, self.pace_changed) = (self.pace + 1, false, now);
        } else if !bad && self.pace > 0 && now.duration_since(self.last_bad.max(self.pace_changed)) >= self.pace_clean {
            (self.pace, self.loosened, self.pace_changed) = (self.pace - 1, true, now);
        }
        before != (self.fec, self.pace)
    }

    pub fn fec_percent(&self) -> u16 { self.fec }

    /// How fast to send, in Mbit/s, for a stream of `kbps` before its repair data; 0 for at once.
    pub fn pace_mbps(&self, kbps: u32) -> u32 {
        let wire = u64::from(kbps) * (100 + u64::from(self.asked)) / 100;
        match PACES[self.pace] { 0 => 0, times => ((wire * u64::from(times)).div_ceil(1000) as u32).max(20) }
    }

    /// What the encoder gets of `kbps`, so that with its repair data the stream stays what it was.
    pub fn encoder_kbps(&self, kbps: u32) -> u32 {
        (u64::from(kbps) * (100 + u64::from(self.asked)) / (100 + u64::from(self.fec))) as u32
    }
}

/// Gates raw pictures before encoding. The native capture cadence is left intact
/// when the negotiated rate is in use.
#[derive(Default)]
pub struct FramePacer {
    next: Option<Instant>,
    limit: u32,
}

impl FramePacer {
    pub fn allow(&mut self, now: Instant, fps: u32, native: u32) -> bool {
        if self.limit != fps {
            self.next = None;
            self.limit = fps;
        }
        if fps >= native {
            return true;
        }
        let period = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
        // Source callbacks can land slightly before the evenly spaced deadline.
        let tolerance = Duration::from_secs_f64(0.25 / f64::from(native.max(1)));
        let due = self.next.unwrap_or(now);
        if now + tolerance < due {
            return false;
        }
        self.next = Some((due + period).max(now + period - tolerance));
        true
    }
}

/// When to send a still picture again (VIDEO-5). The compositor sends none while nothing changes.
/// At first a few repeats a second sharpen the picture and make up for a lost last frame; after
/// that, one a second is enough to keep the stream alive.
#[derive(Default)]
pub struct Still { changed: Option<Instant>, sent: Option<Instant> }

impl Still {
    const SETTLES: Duration = Duration::from_secs(5);

    /// A frame went out: a new picture, or the last one again.
    pub fn sent(&mut self, now: Instant, new: bool) {
        self.sent = Some(now);
        if new { self.changed = Some(now); }
    }

    /// Whether the last picture is due again.
    pub fn due(&self, now: Instant) -> bool {
        let settled = self.changed.is_none_or(|changed| now.duration_since(changed) >= Self::SETTLES);
        // The timer that asks isn't exact.
        let every = Duration::from_millis(if settled { 900 } else { 200 });
        self.sent.is_none_or(|sent| now.duration_since(sent) >= every)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fb(frame: u32, lost: u32, rtt: u32) -> Feedback {
        Feedback {
            last_frame: frame,
            frames_lost: lost,
            frames_recovered: 0,
            idr_requests: 1,
            decode_us_avg: 0,
            present_us_avg: 0,
            rtt_us: rtt,
        }
    }
    fn secs(now: Instant, s: u64) -> Instant {
        now + Duration::from_secs(s)
    }

    #[test]
    fn sustained_loss_decreases_and_clean_windows_recover_within_request() {
        let now = Instant::now();
        let mut c = Controller::new(30_000, now);
        assert_eq!(c.observe(fb(0, 0, 5000), now), None);
        assert_eq!(c.observe(fb(60, 3, 5000), secs(now, 1)), None);
        assert_eq!(c.observe(fb(120, 6, 5000), secs(now, 2)), Some(25_500));
        // Clean for 3 s after the change: back up 10 %
        for t in 3..5 {
            assert_eq!(c.observe(fb(t * 60, 6, 5000), secs(now, t as u64)), None);
        }
        assert_eq!(c.observe(fb(300, 6, 5000), secs(now, 5)), Some(28_050));
        assert_eq!(c.set(100_000, now), 30_000);
        assert_eq!(c.set(4_000, now), 4_000);
        assert_eq!(c.observe(fb(360, 6, 5000), secs(now, 6)), None);
        assert_eq!(c.set(100_000, now), 30_000);
    }

    #[test]
    fn wifi_jitter_is_not_congestion() {
        // The iPad's case: 5 ms at best, wandering to 14 ms with nothing lost
        let now = Instant::now();
        let mut c = Controller::new(40_000, now);
        c.observe(fb(0, 0, 5000), now);
        for t in 1..30u32 {
            let rtt = if t % 2 == 0 { 14_000 } else { 6_000 };
            assert_eq!(c.observe(fb(t * 60, 0, rtt), secs(now, t as u64)), None, "t={t}");
        }
    }

    #[test]
    fn queueing_delay_cuts_gently_and_not_below_half() {
        let now = Instant::now();
        let mut c = Controller::new(10_000, now);
        c.observe(fb(0, 0, 1000), now);
        c.observe(fb(60, 0, 1000), secs(now, 1));
        assert_eq!(c.observe(fb(120, 0, 20_000), secs(now, 2)), None);
        assert_eq!(c.observe(fb(180, 0, 20_000), secs(now, 3)), None);
        assert_eq!(c.observe(fb(240, 0, 20_000), secs(now, 4)), Some(9000));
        let mut rate = 9000;
        for t in 5..40u32 {
            if let Some(r) = c.observe(fb(t * 60, 0, 20_000), secs(now, t as u64)) {
                rate = r;
            }
        }
        // While the delay lasts the baseline rises to it; either way, never
        // below half the request
        assert!(rate >= 5000, "rate {rate}");
    }

    /// Feeds a link one report a second and returns its settings after each.
    fn drive(link: &mut Link, now: Instant, seconds: std::ops::Range<u64>, counts: &mut (u32, u32), each: (u32, u32)) -> Vec<(u16, u32)> {
        seconds.map(|t| {
            (counts.0, counts.1) = (counts.0 + each.0, counts.1 + each.1);
            let report = Feedback { frames_recovered: counts.1, ..fb(t as u32 * 60, counts.0, 0) };
            link.observe(&report, secs(now, t));
            (link.fec_percent(), link.pace_mbps(10_000))
        }).collect()
    }

    #[test]
    fn a_clean_wire_is_never_paced_and_needs_less_repair() {
        let now = Instant::now();
        let mut link = Link::new(20, Duration::from_micros(400), now);
        let seen = drive(&mut link, now, 0..60, &mut (0, 0), (0, 0));
        assert!(seen.iter().all(|&(_, pace)| pace == 0));
        assert_eq!(seen.last().unwrap().0, 10);
        // The bandwidth it no longer needs goes to the picture.
        assert_eq!(link.encoder_kbps(10_000), 10_909);
    }

    #[test]
    fn loss_brings_repair_and_spreads_packets_within_the_same_rate() {
        let now = Instant::now();
        let mut link = Link::new(20, Duration::from_millis(5), now);
        assert_eq!(link.pace_mbps(10_000), 96, "Wi-Fi starts out paced");
        let mut counts = (0, 0);
        let seen = drive(&mut link, now, 0..8, &mut counts, (1, 0));
        assert_eq!(*seen.last().unwrap(), (50, 60));
        assert_eq!(link.encoder_kbps(10_000), 8_000);
        assert_eq!(8_000 * 150, 10_000 * 120, "the same with its repair data");
        // Repairs alone show it's enough: no more, and no less while they go on.
        let seen = drive(&mut link, now, 8..40, &mut counts, (0, 10));
        assert!(seen.iter().all(|&s| s == (50, 60)));
        let seen = drive(&mut link, now, 40..300, &mut counts, (0, 0));
        assert_eq!(*seen.last().unwrap(), (10, 0));
    }

    #[test]
    fn looser_pacing_that_fails_is_tried_less_and_less_often() {
        let now = Instant::now();
        let mut link = Link::new(20, Duration::from_millis(5), now);
        let (mut counts, mut tries) = ((0, 0), Vec::new());
        let mut last = link.pace;
        for t in 0..900 {
            // This link takes 8 times the rate and no more.
            drive(&mut link, now, t..t + 1, &mut counts, (u32::from(last < 2), 0));
            if link.pace < last { tries.push(t); }
            last = link.pace;
        }
        let gaps: Vec<_> = tries.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.len() >= 3 && gaps.windows(2).all(|w| w[1] >= w[0]) && *gaps.last().unwrap() > 2 * gaps[0], "{gaps:?}");
    }

    #[test]
    fn a_new_streams_counts_change_nothing() {
        let now = Instant::now();
        let mut link = Link::new(20, Duration::ZERO, now);
        link.observe(&fb(100, 50, 0), now);
        assert!(!link.observe(&fb(10, 0, 0), secs(now, 1)));
    }

    #[test]
    fn counter_resets_are_safe() {
        let now = Instant::now();
        let mut c = Controller::new(10_000, now);
        c.observe(fb(0, 5, 1000), now);
        assert_eq!(c.observe(fb(0, 0, 1000), secs(now, 1)), None);
        for t in 2..12 {
            assert_eq!(c.observe(fb(0, 0, 1000), secs(now, t)), None);
        }
    }

    #[test]
    fn raising_the_ceiling_keeps_probing_from_the_current_rate() {
        let now = Instant::now();
        let mut controller = Controller::new(6_000, now);
        assert_eq!(controller.set_ceiling(3_000, now), 3_000);
        assert_eq!(controller.set_ceiling(8_000, now), 3_000);
        controller.observe(fb(0, 0, 1000), now);
        controller.observe(fb(60, 0, 1000), secs(now, 1));
        controller.observe(fb(120, 0, 1000), secs(now, 2));
        assert_eq!(controller.observe(fb(180, 0, 1000), secs(now, 3)), Some(3_300));
    }

    #[test]
    fn a_still_picture_is_repeated_quickly_at_first_and_then_rarely() {
        let start = Instant::now();
        let mut still = Still::default();
        still.sent(start, true);
        let mut repeats = Vec::new();
        for tick in 1..=80u64 {
            let now = start + Duration::from_millis(250 * tick);
            if still.due(now) { still.sent(now, false); repeats.push(tick * 250); }
        }
        assert_eq!(repeats.iter().filter(|&&t| t < 5_000).count(), 19);
        assert_eq!(repeats.iter().filter(|&&t| t > 5_000).count(), 15, "one a second");
        let later = start + Duration::from_secs(21);
        still.sent(later, true);
        assert!(still.due(later + Duration::from_millis(250)), "quick again once something changed");
    }

    #[test]
    fn a_thirty_fps_limit_keeps_every_second_sixty_fps_capture() {
        let now = Instant::now();
        let mut pacer = FramePacer::default();
        for frame in 0..12 {
            let next = now + Duration::from_secs_f64(f64::from(frame) / 60.0);
            assert_eq!(pacer.allow(next, 30, 60), frame % 2 == 0);
        }
        assert!(pacer.allow(now + Duration::from_millis(200), 60, 60));
    }
}
