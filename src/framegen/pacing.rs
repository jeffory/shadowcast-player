//! Presentation timing for interpolated video.
//!
//! Interpolating between real frames A and B needs B, so everything is shown
//! a fixed delay `D` after capture. With source period `P` and multiplier
//! `M`, real frame B is shown at `t_B + D` and the k-th generated frame
//! between A and B at `t_B + D - P + k·P/M`. The first generated frame must
//! be ready when shown, which needs `D >= P·(1 - 1/M) + work`, where `work`
//! is the time to produce it. `work` varies frame to frame (decode time,
//! and frames reach the worker only when the render loop next polls), so it
//! is budgeted as mean + 2 standard deviations rather than the mean: frames
//! slower than the budget are shown late, which reads as judder. The latency
//! cost is therefore "most of one source frame + typical-worst compute".

use std::time::Duration;

/// Fixed slack on top of the statistical budget.
const MARGIN: Duration = Duration::from_millis(1);

/// Standard deviations of `work` to budget for (~97–98% of frames on time
/// for roughly normal jitter).
const WORK_SIGMAS: f64 = 2.0;

/// Smoothing factor for the running estimates (higher reacts faster).
const EMA_ALPHA: f64 = 0.1;

/// Consecutive out-of-range intervals after which the source is taken to
/// have changed rate (e.g. 30 -> 120 fps at the same size) rather than
/// stalled: the estimate restarts from their mean. A single stall or a
/// burst of a few never reaches this many in a row.
const RATE_CHANGE_RUN: u32 = 8;

#[derive(Debug, Default)]
pub struct Pacer {
    period_s: Option<f64>,
    work_s: Option<f64>,
    /// Exponentially weighted variance of `work`, in s².
    work_var: f64,
    /// Consecutive intervals rejected as outliers, and their sum in s.
    outlier_run: u32,
    outlier_sum_s: f64,
}

fn ema(current: Option<f64>, sample: f64) -> f64 {
    match current {
        None => sample,
        Some(c) => c + EMA_ALPHA * (sample - c),
    }
}

impl Pacer {
    /// Feeds the capture interval between two consecutive real frames.
    /// Outliers (a hiccup or a pause) are ignored so one stall doesn't shift
    /// the whole schedule.
    /// A sustained run of out-of-range intervals is a rate change, not a
    /// stall, and replaces the estimate.
    pub fn observe_period(&mut self, interval: Duration) {
        let s = interval.as_secs_f64();
        if !(s > 0.0 && s < 0.5) {
            return;
        }
        if let Some(p) = self.period_s {
            if s > p * 3.0 || s < p / 3.0 {
                self.outlier_run += 1;
                self.outlier_sum_s += s;
                if self.outlier_run >= RATE_CHANGE_RUN {
                    self.period_s = Some(self.outlier_sum_s / self.outlier_run as f64);
                    self.outlier_run = 0;
                    self.outlier_sum_s = 0.0;
                }
                return;
            }
        }
        self.outlier_run = 0;
        self.outlier_sum_s = 0.0;
        self.period_s = Some(ema(self.period_s, s));
    }

    /// Feeds the time from a real frame's capture until all frames generated
    /// from it were ready.
    pub fn observe_work(&mut self, work: Duration) {
        let x = work.as_secs_f64();
        if let Some(mean) = self.work_s {
            // Incremental EW variance (West 1979 form).
            let d = x - mean;
            self.work_var = (1.0 - EMA_ALPHA) * (self.work_var + EMA_ALPHA * d * d);
        }
        self.work_s = Some(ema(self.work_s, x));
    }

    /// Work time to plan for: mean plus `WORK_SIGMAS` standard deviations.
    fn work_budget_s(&self) -> f64 {
        self.work_s.unwrap_or(0.0) + WORK_SIGMAS * self.work_var.sqrt()
    }

    #[cfg(test)]
    pub fn period(&self) -> Option<Duration> {
        self.period_s.map(Duration::from_secs_f64)
    }

    pub fn work(&self) -> Option<Duration> {
        self.work_s.map(Duration::from_secs_f64)
    }

    /// Delay from capture to display, for multiplier `m`. `None` until a
    /// source period has been measured.
    pub fn delay(&self, m: u32) -> Option<Duration> {
        let p = self.period_s?;
        let m = m.max(1) as f64;
        Some(Duration::from_secs_f64(p * (1.0 - 1.0 / m) + self.work_budget_s()) + MARGIN)
    }

    /// Display offsets, relative to the newer real frame's capture time, for
    /// the generated frames `1..m` followed by the real frame itself.
    pub fn schedule(&self, m: u32) -> Option<Vec<Duration>> {
        let p = self.period_s?;
        let d = self.delay(m)?.as_secs_f64();
        let mut out: Vec<Duration> = (1..m)
            .map(|k| Duration::from_secs_f64(d - p + k as f64 * p / m as f64))
            .collect();
        out.push(Duration::from_secs_f64(d));
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: f64) -> Duration {
        Duration::from_secs_f64(v / 1000.0)
    }

    fn approx(a: Duration, b_ms: f64) {
        let a_ms = a.as_secs_f64() * 1000.0;
        assert!((a_ms - b_ms).abs() < 0.01, "{a_ms} != {b_ms}");
    }

    #[test]
    fn no_schedule_before_period_known() {
        assert!(Pacer::default().schedule(2).is_none());
    }

    #[test]
    fn two_x_at_60fps() {
        let mut p = Pacer::default();
        p.observe_period(ms(16.0));
        p.observe_work(ms(4.0));
        // D = 16 * 1/2 + 4 + 1 = 13 ms; generated frame at D - 16 + 8 = 5 ms.
        let s = p.schedule(2).unwrap();
        assert_eq!(s.len(), 2);
        approx(s[0], 5.0);
        approx(s[1], 13.0);
        // Generated frame is shown no earlier than it can be ready.
        assert!(s[0] >= ms(4.0));
    }

    #[test]
    fn three_x_spacing_is_even() {
        let mut p = Pacer::default();
        p.observe_period(ms(15.0));
        let s = p.schedule(3).unwrap();
        approx(s[1] - s[0], 5.0);
        approx(s[2] - s[1], 5.0);
    }

    #[test]
    fn jittery_work_gets_a_bigger_budget() {
        let steady = {
            let mut p = Pacer::default();
            p.observe_period(ms(16.0));
            for _ in 0..200 {
                p.observe_work(ms(13.0));
            }
            p.delay(2).unwrap()
        };
        let jittery = {
            let mut p = Pacer::default();
            p.observe_period(ms(16.0));
            for i in 0..200 {
                p.observe_work(ms(if i % 2 == 0 { 10.0 } else { 16.0 }));
            }
            p.delay(2).unwrap()
        };
        // Same mean (13 ms), but ±3 ms jitter must add roughly 2σ = 6 ms.
        let extra = (jittery - steady).as_secs_f64() * 1000.0;
        assert!((5.0..7.0).contains(&extra), "extra budget {extra} ms");
    }

    #[test]
    fn sustained_faster_rate_is_adopted() {
        // 30 fps -> 120 fps on the same resolution: every new interval is
        // far below a third of the old estimate.
        let mut p = Pacer::default();
        for _ in 0..50 {
            p.observe_period(ms(33.3));
        }
        for _ in 0..20 {
            p.observe_period(ms(8.3));
        }
        let period = p.period().unwrap().as_secs_f64() * 1000.0;
        assert!((period - 8.3).abs() < 0.5, "period stuck at {period} ms");
    }

    #[test]
    fn sustained_slower_rate_is_adopted() {
        let mut p = Pacer::default();
        for _ in 0..50 {
            p.observe_period(ms(8.3));
        }
        for _ in 0..20 {
            p.observe_period(ms(33.3));
        }
        let period = p.period().unwrap().as_secs_f64() * 1000.0;
        assert!((period - 33.3).abs() < 1.0, "period stuck at {period} ms");
    }

    #[test]
    fn scattered_outliers_still_ignored() {
        let mut p = Pacer::default();
        p.observe_period(ms(16.0));
        for _ in 0..20 {
            p.observe_period(ms(200.0));
            p.observe_period(ms(16.0));
        }
        approx(p.period().unwrap(), 16.0);
    }

    #[test]
    fn outlier_interval_ignored() {
        let mut p = Pacer::default();
        p.observe_period(ms(16.0));
        p.observe_period(ms(200.0));
        approx(p.period().unwrap(), 16.0);
    }
}
