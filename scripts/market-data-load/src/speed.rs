//! Speed-test step evaluation. Pure logic: the controller supplies counter samples and
//! latency observations, and this module decides whether one rate step was sustained.
use crate::{Percentiles, percentiles};
use serde::{Deserialize, Serialize};

/// Cumulative counters read once per second. `at` is the controller's monotonic clock.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Sample {
    pub at: f64,
    pub sent: u64,
    pub unsent: u64,
    pub outbox: u64,
    pub accepted: u64,
    pub stored: u64,
    pub duplicates: u64,
    pub rejected: u64,
    pub retries: u64,
    pub reconnects: u64,
    pub queue_depth: u64,
    pub generator_stall_ms: f64,
}

impl Sample {
    /// Events the source sent that are not yet accounted for durably.
    pub fn backlog(&self) -> i64 {
        self.sent as i64 - (self.stored + self.duplicates + self.rejected) as i64
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Limits {
    /// Achieved send rate must reach this fraction of the requested rate.
    pub sent_fraction: f64,
    /// Durable store rate must reach this fraction of the achieved send rate.
    pub stored_fraction: f64,
    /// Backlog may grow by at most this fraction of the events sent in the window.
    pub backlog_growth_fraction: f64,
    /// Schedule-to-commit p99 limit.
    pub p99_ms: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            sent_fraction: 0.97,
            stored_fraction: 0.97,
            backlog_growth_fraction: 0.03,
            p99_ms: 1000.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Pass,
    Fail,
    /// The generator, not the target, could not reach the requested rate.
    GeneratorLimited,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StepResult {
    pub rate: u64,
    pub seconds: f64,
    pub sent_rate: f64,
    pub accepted_rate: f64,
    pub stored_rate: f64,
    pub backlog_start: i64,
    pub backlog_end: i64,
    pub queue_depth_max: u64,
    pub outbox_max: u64,
    pub generator_stall_ms_max: f64,
    pub latency_ms: Percentiles,
    pub outcome: Outcome,
    pub reasons: Vec<String>,
}

/// Evaluates one measurement window. Missing telemetry fails closed.
pub fn evaluate(
    rate: u64,
    window: &[Sample],
    latencies: Vec<f64>,
    generator_only: bool,
    limits: Limits,
) -> StepResult {
    let latency_ms = percentiles(latencies);
    let mut result = StepResult {
        rate,
        seconds: 0.,
        sent_rate: 0.,
        accepted_rate: 0.,
        stored_rate: 0.,
        backlog_start: 0,
        backlog_end: 0,
        queue_depth_max: window.iter().map(|s| s.queue_depth).max().unwrap_or(0),
        outbox_max: window.iter().map(|s| s.outbox).max().unwrap_or(0),
        generator_stall_ms_max: window
            .iter()
            .map(|s| s.generator_stall_ms)
            .fold(0., f64::max),
        latency_ms,
        outcome: Outcome::Fail,
        reasons: Vec::new(),
    };
    let (Some(first), Some(last)) = (window.first(), window.last()) else {
        result.reasons.push("no telemetry in the window".into());
        return result;
    };
    let dt = last.at - first.at;
    if window.len() < 3 || dt <= 0. {
        result.reasons.push("too few telemetry samples".into());
        return result;
    }
    let delta = |f: fn(&Sample) -> u64| f(last).saturating_sub(f(first));
    let counters_reset = last.stored < first.stored || last.accepted < first.accepted;
    result.seconds = dt;
    result.sent_rate = delta(|s| s.sent) as f64 / dt;
    result.accepted_rate = delta(|s| s.accepted) as f64 / dt;
    result.stored_rate = delta(|s| s.stored) as f64 / dt;
    result.backlog_start = first.backlog();
    result.backlog_end = last.backlog();

    let mut generator_limited = false;
    if delta(|s| s.unsent) > 0 || result.sent_rate < limits.sent_fraction * rate as f64 {
        // A full outbox means the service stopped reading its socket fast enough.
        if result.outbox_max as f64 > 0.1 * rate as f64 {
            result.reasons.push(format!(
                "service stopped keeping up with its feed: sent {:.0}/s of {rate}/s, outbox peaked at {} events",
                result.sent_rate, result.outbox_max
            ));
        } else {
            generator_limited = true;
            result.reasons.push(format!(
                "load generator reached only {:.0}/s of {rate}/s",
                result.sent_rate
            ));
        }
    }
    if !generator_only {
        if counters_reset {
            result
                .reasons
                .push("service counters went backwards (restart)".into());
        }
        if delta(|s| s.retries) > 0 {
            result.reasons.push(format!(
                "{} publish retries (transport or database errors)",
                delta(|s| s.retries)
            ));
        }
        if delta(|s| s.reconnects) > 0 {
            result
                .reasons
                .push("provider connection dropped and reconnected".into());
        }
        if delta(|s| s.rejected) > 0 {
            result
                .reasons
                .push(format!("{} events rejected", delta(|s| s.rejected)));
        }
        if delta(|s| s.duplicates) > 0 {
            result
                .reasons
                .push(format!("{} unexpected duplicates", delta(|s| s.duplicates)));
        }
        if result.stored_rate < limits.stored_fraction * result.sent_rate {
            result.reasons.push(format!(
                "storage fell behind: stored {:.0}/s while {:.0}/s arrived",
                result.stored_rate, result.sent_rate
            ));
        }
        let growth = result.backlog_end - result.backlog_start;
        let allowed = limits.backlog_growth_fraction * delta(|s| s.sent) as f64 + 50.;
        if growth as f64 > allowed {
            result
                .reasons
                .push(format!("backlog grew by {growth} events"));
        }
        if result.latency_ms.count == 0 {
            result.reasons.push("no latency samples".into());
        } else if result.latency_ms.p99 > limits.p99_ms {
            result.reasons.push(format!(
                "p99 latency {:.0} ms over the {:.0} ms limit",
                result.latency_ms.p99, limits.p99_ms
            ));
        }
    }
    result.outcome = if result.reasons.is_empty() {
        Outcome::Pass
    } else if generator_limited && result.reasons.len() == 1 {
        Outcome::GeneratorLimited
    } else {
        Outcome::Fail
    };
    result
}

/// Events per second for each fully used core, from average container CPU in percent.
/// Returns `None` when CPU telemetry is missing or too small to divide by.
pub fn per_core(rate: f64, cpu_percent: f64) -> Option<f64> {
    (cpu_percent >= 1.).then(|| rate / (cpu_percent / 100.))
}

/// Rounds to two significant figures so step rates read like a speed test.
pub fn nice(rate: u64) -> u64 {
    if rate < 100 {
        return rate.max(1);
    }
    let magnitude = 10u64.pow(rate.ilog10() - 1);
    (rate + magnitude / 2) / magnitude * magnitude
}

/// Next rate between a passing and a failing rate, or `None` once they are within 10%.
pub fn bisect(pass: u64, fail: u64) -> Option<u64> {
    if fail <= pass || (fail - pass) * 10 <= pass {
        return None;
    }
    let mid = nice(pass + (fail - pass) / 2);
    (mid > pass && mid < fail).then_some(mid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(rate: u64, stored_fraction: f64, seconds: u64) -> Vec<Sample> {
        (0..=seconds)
            .map(|t| {
                let sent = rate * t;
                Sample {
                    at: t as f64,
                    sent,
                    accepted: sent,
                    stored: (sent as f64 * stored_fraction) as u64,
                    ..Sample::default()
                }
            })
            .collect()
    }

    #[test]
    fn sustained_step_passes() {
        let r = evaluate(
            1000,
            &window(1000, 1., 10),
            vec![5.; 200],
            false,
            Limits::default(),
        );
        assert_eq!(r.outcome, Outcome::Pass, "{:?}", r.reasons);
        assert!((r.stored_rate - 1000.).abs() < 1.);
    }

    #[test]
    fn storage_falling_behind_fails() {
        let r = evaluate(
            1000,
            &window(1000, 0.8, 10),
            vec![5.; 200],
            false,
            Limits::default(),
        );
        assert_eq!(r.outcome, Outcome::Fail);
        assert!(r.reasons.iter().any(|x| x.contains("storage fell behind")));
        assert!(r.reasons.iter().any(|x| x.contains("backlog grew")));
    }

    #[test]
    fn latency_and_missing_samples_fail_closed() {
        let slow = evaluate(
            1000,
            &window(1000, 1., 10),
            vec![1500.; 200],
            false,
            Limits::default(),
        );
        assert_eq!(slow.outcome, Outcome::Fail);
        let none = evaluate(
            1000,
            &window(1000, 1., 10),
            vec![],
            false,
            Limits::default(),
        );
        assert_eq!(none.outcome, Outcome::Fail);
        let empty = evaluate(1000, &[], vec![5.], false, Limits::default());
        assert_eq!(empty.outcome, Outcome::Fail);
    }

    #[test]
    fn short_send_is_generator_limited_unless_outbox_is_backed_up() {
        let mut w = window(500, 1., 10);
        let limited = evaluate(1000, &w, vec![5.; 100], false, Limits::default());
        assert_eq!(limited.outcome, Outcome::GeneratorLimited);
        for s in &mut w {
            s.outbox = 900;
        }
        let backpressure = evaluate(1000, &w, vec![5.; 100], false, Limits::default());
        assert_eq!(backpressure.outcome, Outcome::Fail);
        assert!(backpressure.reasons[0].contains("stopped keeping up"));
    }

    #[test]
    fn errors_and_restarts_fail() {
        let mut w = window(1000, 1., 10);
        w.last_mut().unwrap().retries = 1;
        assert_eq!(
            evaluate(1000, &w, vec![5.; 100], false, Limits::default()).outcome,
            Outcome::Fail
        );
        let mut w = window(1000, 1., 10);
        w[0].stored = 10;
        w.last_mut().unwrap().stored = 0;
        let r = evaluate(1000, &w, vec![5.; 100], false, Limits::default());
        assert!(r.reasons.iter().any(|x| x.contains("restart")));
    }

    #[test]
    fn generator_only_ignores_service_counters() {
        let r = evaluate(1000, &window(1000, 0., 10), vec![], true, Limits::default());
        assert_eq!(r.outcome, Outcome::Pass, "{:?}", r.reasons);
    }

    #[test]
    fn efficiency_needs_cpu_telemetry() {
        assert_eq!(per_core(1500., 60.), Some(2500.));
        assert_eq!(per_core(1500., 200.), Some(750.));
        assert_eq!(per_core(1500., 0.), None);
    }

    #[test]
    fn rates_round_and_bisect_to_ten_percent() {
        assert_eq!(nice(1536), 1500);
        assert_eq!(nice(1550), 1600);
        assert_eq!(nice(25_600), 26_000);
        assert_eq!(nice(80), 80);
        assert_eq!(bisect(1000, 2000), Some(1500));
        assert_eq!(bisect(1000, 1100), None);
        assert_eq!(bisect(2000, 1000), None);
        let (mut pass, mut fail) = (1600, 3200);
        while let Some(mid) = bisect(pass, fail) {
            if mid <= 2400 { pass = mid } else { fail = mid }
        }
        assert!((fail - pass) * 10 <= pass);
    }
}
