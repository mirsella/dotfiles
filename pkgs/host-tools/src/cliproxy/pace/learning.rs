use super::{DAY, HOUR, Pattern, Window};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

const HORIZON: i64 = 6 * HOUR;

#[derive(Serialize, Deserialize)]
struct Prediction {
    at: i64,
    start: Window,
    raw: f64,
    adjusted: f64,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Feedback {
    pending: Option<Prediction>,
    observed: f64,
    expected: f64,
    pub(super) checks: u32,
    pub(super) error: f64,
}

impl Feedback {
    // Validate non-overlapping predictions made before seeing their outcomes.
    // Track absolute error on the corrected forecast, bias on the raw one.
    pub(super) fn adjust(&mut self, now: i64, current: Window, pattern: &mut Pattern) {
        if let Some(p) = &self.pending {
            let elapsed = now - p.at;
            if !(0..=HORIZON + 600).contains(&elapsed)
                || (current.reset - p.start.reset).abs() > 60
                || current.used < p.start.used
                || current.used >= 100.
            {
                self.pending = None;
            } else if elapsed >= HORIZON {
                let spent = current.used - p.start.used;
                self.observed = self.observed * 0.85 + spent;
                self.expected = self.expected * 0.85 + p.raw;
                self.checks += 1;
                self.error += ((spent - p.adjusted).abs() - self.error) / self.checks.min(8) as f64;
                self.pending = None;
            }
        }
        // A ten-point prior limits the effect of quantization and short bursts.
        let factor = ((self.observed + 10.) / (self.expected + 10.)).clamp(0.7, 1.3);
        if self.pending.is_none() && current.used < 100. && now + HORIZON < current.reset {
            let raw = pattern.demand(now, now + HORIZON);
            self.pending = Some(Prediction {
                at: now,
                start: current,
                raw,
                adjusted: raw * factor,
            });
        }
        pattern.daily *= factor;
        for value in pattern
            .hourly
            .iter_mut()
            .chain(pattern.weekend.iter_mut().flatten())
        {
            *value *= factor;
        }
    }
}

const BIN: i64 = 600;
type Counts = BTreeMap<i64, u32>;

// Compare the two meters over the same stretch of a five-hour window.
// The first reading can be mid-window; neither reset nor a cap is a delta.
#[derive(Serialize, Deserialize)]
struct PairedWindow {
    week: Window,
    session: Window,
    weekly_spent: f64,
    session_spent: f64,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct SessionCost(Vec<PairedWindow>);

impl SessionCost {
    pub(super) fn observe(
        &mut self,
        now: i64,
        week: Window,
        session: Option<Window>,
    ) -> Option<f64> {
        self.0.retain(|p| p.session.reset > now - super::HISTORY);
        if let Some(s) = session.filter(|s| {
            (1..=5 * HOUR + 60).contains(&(s.reset - now))
                && (0.0..100.0).contains(&s.used)
                && week.used < 100.
        }) {
            if let Some(p) = self.0.last_mut().filter(|p| {
                (p.session.reset - s.reset).abs() <= 60 && (p.week.reset - week.reset).abs() <= 60
            }) {
                let weekly = week.used - p.week.used;
                let spent = s.used - p.session.used;
                if weekly >= p.weekly_spent && spent >= p.session_spent {
                    p.weekly_spent = weekly;
                    p.session_spent = spent;
                }
            } else {
                self.0.push(PairedWindow {
                    week,
                    session: s,
                    weekly_spent: 0.,
                    session_spent: 0.,
                });
            }
        }
        // Avoid projecting multiple future caps from a single short burst.
        let mut weekly = 0.;
        let mut spent = 0.;
        let mut windows = 0;
        for p in &self.0 {
            if p.weekly_spent >= 0.5 && p.session_spent >= 5. {
                weekly += p.weekly_spent;
                spent += p.session_spent;
                windows += 1;
            }
        }
        (windows >= 2 && spent >= 50.).then(|| spent / weekly)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Traffic {
    last: Option<(i64, u64)>,
    pub(super) local: Counts,
    peer: Counts,
}

#[derive(Serialize)]
pub(super) struct Split {
    from: i64,
    until: i64,
    seconds: i64,
    mine: f64,
    other: f64,
}

impl Traffic {
    pub(super) fn recent(&self, now: i64) -> u64 {
        let end = now / BIN * BIN;
        [&self.local, &self.peer]
            .into_iter()
            .flat_map(|counts| counts.range(end - 2 * BIN..end))
            .map(|(_, &count)| u64::from(count))
            .sum()
    }

    pub(super) fn receive(&mut self, now: i64, counts: &[(i64, u32)]) -> bool {
        let mut changed = false;
        for &(at, count) in counts {
            if (now - 7 * DAY..=now - BIN).contains(&at) && at % BIN == 0 {
                changed |= self.peer.insert(at, count) != Some(count);
            }
        }
        changed
    }

    // The local auth-files response already has per-login ten-minute counters.
    // Don't drain the gateway's usage queue or keep request contents.
    pub(super) fn record(&mut self, now: i64, file: &Value) {
        self.local.retain(|&t, _| t >= now - 7 * DAY);
        self.peer.retain(|&t, _| t >= now - 7 * DAY);
        let Some(success) = file["success"].as_u64() else {
            return;
        };
        let start = now / BIN * BIN;
        let since = match self.last {
            Some((at, n)) if n <= success && at <= now => at,
            _ => start + BIN,
        };
        self.last = Some((since, success));
        if start <= since {
            return;
        }
        let Some(rows) = file["recent_requests"].as_array() else {
            return;
        };
        for (i, row) in rows.iter().rev().enumerate().skip(1) {
            let t = start - i as i64 * BIN;
            if t < since {
                break;
            }
            let label = |s| {
                DateTime::from_timestamp(s, 0)
                    .unwrap()
                    .with_timezone(&Local)
                    .format("%H:%M")
                    .to_string()
            };
            if row["time"] != format!("{}-{}", label(t), label(t + BIN)) {
                eprintln!("Pace: gateway time bucket mismatch; omitting unverified activity");
                return;
            }
            if let Some(n) = row["success"].as_u64().and_then(|n| n.try_into().ok()) {
                self.local.insert(t, n);
            }
        }
        self.last = Some((start, success));
    }

    // The meter is account-wide. Estimate background spending during quiet
    // intervals and subtract that rate from active ones. Only compare bins
    // covered by both peers or by the shared gateway, in this cycle.
    pub(super) fn split(
        &self,
        samples: &[(i64, Window)],
        current: Window,
        is_server: bool,
    ) -> Option<Split> {
        let reading = |t: i64| {
            let i = samples.partition_point(|s| s.0 < t);
            samples[i.saturating_sub(1)..]
                .iter()
                .take(2)
                .min_by_key(|s| (s.0 - t).abs())
                .filter(|s| (s.0 - t).abs() <= 210 && (s.1.reset - current.reset).abs() <= 60)
                .map(|s| s.1.used)
        };
        let mut spend = [0.; 2];
        let mut bins = [0; 2];
        let mut from = None;
        let mut until = 0;
        for (&t, &n) in &self.local {
            let active = if is_server {
                n > 0
            } else {
                let Some(&peer) = self.peer.get(&t) else {
                    continue;
                };
                n > 0 || peer > 0
            };
            let (Some(a), Some(b)) = (reading(t), reading(t + BIN)) else {
                continue;
            };
            if b < a || b >= 100. {
                continue;
            }
            let active = usize::from(active);
            spend[active] += b - a;
            bins[active] += 1;
            from.get_or_insert(t);
            until = t + BIN;
        }
        let seconds = (bins[0] + bins[1]) * BIN;
        let total = spend[0] + spend[1];
        if bins[0] < 6 || seconds < 6 * HOUR || total < 1. || (1..6).contains(&bins[1]) {
            return None;
        }
        let mine = (spend[1] - spend[0] * bins[1] as f64 / bins[0] as f64).max(0.);
        Some(Split {
            from: from?,
            until,
            seconds,
            mine,
            other: total - mine,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learns_session_cost_only_from_paired_uncapped_deltas() {
        let mut cost = SessionCost::default();
        let mut read = |hour, weekly, used, reset| {
            cost.observe(
                hour * HOUR,
                Window {
                    used: weekly,
                    reset: 7 * DAY,
                },
                Some(Window {
                    used,
                    reset: reset * HOUR,
                }),
            )
        };
        assert_eq!(read(1, 10., 20., 5), None);
        assert_eq!(read(2, 13., 80., 5), None);
        assert_eq!(read(3, 16., 100., 5), None);
        assert_eq!(read(6, 21., 10., 10), None);
        assert_eq!(read(7, 22., 30., 10), Some(20.));
        assert_eq!(read(8, 21., 35., 10), Some(20.));
        assert_eq!(
            cost.observe(
                32 * DAY,
                Window {
                    used: 0.,
                    reset: 35 * DAY
                },
                None
            ),
            None
        );
    }

    #[test]
    fn background_requires_both_hosts_and_subtracts_concurrent_use() {
        let mut traffic = Traffic::default();
        let meter = |i: i64| Window {
            used: i as f64 * 0.1 + (i / 2) as f64 * 0.3,
            reset: 7 * DAY,
        };
        let samples: Vec<_> = (0..=48).map(|i| (i * BIN, meter(i))).collect();
        traffic.local = (0..48).map(|i| (i * BIN, 0)).collect();
        assert!(traffic.split(&samples, meter(48), false).is_none());
        let peer: Vec<_> = (0..48).map(|i| (i * BIN, (i % 2) as u32)).collect();
        assert!(traffic.receive(48 * BIN, &peer));
        assert!(!traffic.receive(48 * BIN, &peer));
        assert_eq!(traffic.recent(48 * BIN), 1);
        let split = traffic.split(&samples, meter(48), false).unwrap();
        assert!((split.mine - 7.2).abs() < 0.001);
        assert!((split.other - 4.8).abs() < 0.001);
        let server = Traffic {
            local: traffic.peer.clone(),
            ..Default::default()
        };
        assert_eq!(
            server.split(&samples, meter(48), true).unwrap().mine,
            split.mine
        );
        assert!(
            traffic
                .split(
                    &samples,
                    Window {
                        used: 0.,
                        reset: 14 * DAY
                    },
                    false
                )
                .is_none()
        );
    }

    #[test]
    fn corrects_forward_predictions_but_not_across_caps_or_resets() {
        let mut feedback = Feedback::default();
        let mut run = |t, used, reset| {
            let mut p = Pattern {
                daily: 24.,
                hourly: [1.; 24],
                weekend: Some([1.; 24]),
                seconds: DAY,
            };
            feedback.adjust(t, Window { used, reset }, &mut p);
            (p.daily, feedback.checks, feedback.error)
        };
        assert_eq!(run(0, 0., 7 * DAY).0, 24.);
        let (daily, n, error) = run(HORIZON, 9., 7 * DAY);
        assert!(daily > 24. && n == 1 && error == 3.);
        assert_eq!(run(2 * HORIZON, 100., 7 * DAY).1, 1);
        assert_eq!(run(3 * HORIZON, 2., 14 * DAY).1, 1);
    }
}
