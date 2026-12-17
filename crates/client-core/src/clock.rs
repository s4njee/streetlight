//! Translate host timestamps using the lowest-delay pings from a short rolling window.

use std::collections::VecDeque;

const FRESH_US: u64 = 6_000_000;
pub const MAX_ONE_WAY_ERROR_US: u64 = 2_000;

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct ClockReport {
    /// Host time minus viewer time.
    pub offset_us: i64,
    /// Half the selected ping round trip, plus an allowance for clock drift since it arrived.
    pub error_bound_us: u64,
    pub age_us: u64,
}

impl ClockReport {
    pub fn usable_for_one_way(self) -> bool {
        self.error_bound_us <= MAX_ONE_WAY_ERROR_US
    }

    pub(crate) fn host_to_local(self, host_us: u32, now: u64) -> u64 {
        translate(host_us, now, self.offset_us)
    }
}

pub(crate) fn translate(host_us: u32, local_now: u64, offset: i64) -> u64 {
    let host_now = local_now.wrapping_add_signed(offset);
    let delta = host_us.wrapping_sub(host_now as u32) as i32;
    local_now.saturating_add_signed(i64::from(delta))
}

#[derive(Default)]
pub(crate) struct Clock {
    samples: VecDeque<Sample>,
}

struct Sample {
    received: u64,
    rtt: u32,
    offset: i64,
}

impl Clock {
    pub(crate) fn observe(&mut self, sent: u64, host: u64, received: u64) -> Option<u32> {
        let rtt = u32::try_from(received.checked_sub(sent)?).ok()?;
        let midpoint = sent + u64::from(rtt / 2);
        let offset = i64::try_from(host)
            .ok()?
            .checked_sub(i64::try_from(midpoint).ok()?)?;
        let cutoff = received.saturating_sub(FRESH_US);
        while self.samples.front().is_some_and(|s| s.received < cutoff) {
            self.samples.pop_front();
        }
        if self.samples.len() == 8 {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample {
            received,
            rtt,
            offset,
        });
        Some(rtt)
    }

    pub(crate) fn report(&self, now: u64) -> Option<ClockReport> {
        self.samples
            .iter()
            .rev()
            .filter_map(|sample| {
                let age = now.saturating_sub(sample.received);
                // Allow 100 ppm of relative drift until the sample expires.
                let bound = u64::from(sample.rtt).div_ceil(2) + age.div_ceil(10_000);
                (age <= FRESH_US).then_some(ClockReport {
                    offset_us: sample.offset,
                    error_bound_us: bound,
                    age_us: age,
                })
            })
            .min_by_key(|report| report.error_bound_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_way_confidence_follows_the_bound_and_sample_age() {
        let mut clock = Clock::default();
        assert!(clock.report(0).is_none());
        assert_eq!(clock.observe(6000, 6100, 5000), None);
        assert_eq!(clock.observe(1000, 5000, 6000), Some(5000));
        assert!(!clock.report(6000).unwrap().usable_for_one_way());
        clock.observe(8000, 9400, 8800);
        let report = clock.report(8800).unwrap();
        assert_eq!(report.offset_us, 1000);
        assert_eq!(report.error_bound_us, 400);
        assert!(report.usable_for_one_way());
        assert!(clock.report(8800 + FRESH_US + 1).is_none());
    }

    #[test]
    fn truncated_host_timestamp_wraps_near_the_current_clock() {
        let now = u64::from(u32::MAX) + 200;
        let captured = now - 500;
        assert_eq!(translate((captured + 1000) as u32, now, 1000), captured);
        assert_eq!(translate((captured - 1000) as u32, now, -1000), captured);
    }
}
