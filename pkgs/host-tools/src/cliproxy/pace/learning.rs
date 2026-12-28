use super::{BIN, Counts, DAY, HOUR, History, Pattern, Window, direct};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const HORIZON: i64 = 6 * HOUR;

// Record a prediction before observing its outcome. For a reset we compare
// against the last pre-refill reading, never the first value of the next week.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Score {
    pending: Option<(i64, Window, f64)>,
    errors: Vec<(i64, f64)>,
}

impl Score {
    fn check(&mut self, now: i64, current: Window, pattern: &Pattern, horizon: Option<i64>) {
        self.errors.retain(|(at, _)| *at >= now - super::HISTORY);
        if let Some((due, start, predicted)) = self.pending {
            if (start.reset - current.reset).abs() > 60
                || current.used < start.used
                || now > due + BIN
            {
                self.pending = None;
            } else if now >= due || (horizon.is_none() && due - now <= BIN) {
                self.errors.push((now, current.used - predicted));
                self.pending = None;
            }
        }
        let due = horizon.map_or(current.reset, |h| now + h);
        if self.pending.is_none()
            && current.used < 100.
            && due <= current.reset
            && (horizon.is_some() || (HOUR..=DAY).contains(&(due - now)))
        {
            self.pending = Some((
                due,
                current,
                (current.used + pattern.demand(now, due)).min(100.),
            ));
        }
    }

    fn metrics(&self) -> Value {
        let count = self.errors.len();
        serde_json::json!({"n":count,
            "mae":(count>0).then(|| self.errors.iter().map(|(_,e)| e.abs()).sum::<f64>() / count as f64),
            "last":self.errors.last().map(|(_,e)| e)})
    }
}

#[derive(Serialize, Deserialize)]
struct Prediction {
    at: i64,
    start: Window,
    raw: f64,
    adjusted: f64,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Feedback {
    #[serde(default)]
    scores: [Score; 3],
    pending: Option<Prediction>,
    observed: f64,
    expected: f64,
    pub(super) checks: u32,
    pub(super) error: f64,
}

impl Feedback {
    pub(super) fn accuracy(&self) -> Value {
        serde_json::json!({"6h":self.scores[0].metrics(),"24h":self.scores[1].metrics(),
            "reset":self.scores[2].metrics()})
    }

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
        for (score, h) in self.scores.iter_mut().zip([Some(HORIZON), Some(DAY), None]) {
            score.check(now, current, pattern, h);
        }
    }
}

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

// OpenAI reports its weekly meter in whole percents, rounded up. Estimate the
// decimal from gateway work since the last tick and the work recent points took.
// The estimate always stays within the reported point.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Decimal {
    last: Option<(i64, Window)>,
    // Work past the current point's start. Unknown after a gap, until the next tick.
    into: Option<f64>,
    since: f64, // Work since the reading that showed the last tick.
    work: f64,
    points: f64,
}

impl Decimal {
    pub(super) fn observe(
        &mut self,
        now: i64,
        week: Window,
        work: impl Fn(i64, i64) -> f64,
    ) -> Option<f64> {
        let (at, old) = self.last.replace((now, week))?;
        if week.used == 0. {
            (self.into, self.since) = (Some(0.), 0.);
            return None;
        }
        // The reset time only settles once a new week has some use.
        let same_week = old.used == 0. || (week.reset - old.reset).abs() <= 60;
        if !same_week || week.used < old.used || now - at > 2 * HOUR {
            self.into = None;
            return None;
        }
        let added = work(at, now);
        self.since += added;
        if week.used == old.used {
            self.into = self.into.map(|w| w + added);
        } else {
            // The first point shows up with the first use, not after a full point.
            let passed = week.used - old.used.max(1.);
            if self.into.is_some() && old.used > 0. {
                self.work = self.work * 0.95 + self.since;
                self.points = self.points * 0.95 + passed;
            }
            // The tick happened somewhere in this interval.
            self.into = Some(match (self.into, self.per_point()) {
                (Some(w), Some(size)) => (w + added - size * passed).clamp(0., added),
                _ => added / 2.,
            });
            self.since = 0.;
        }
        let part = (self.into? / self.per_point()?).min(1.);
        (week.used < 100. && week.used.fract() == 0.).then_some(week.used - 1. + part)
    }

    fn per_point(&self) -> Option<f64> {
        (self.points > 1.9 && self.work > 0.).then(|| self.work / self.points)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Traffic {
    last: Option<(i64, u64)>,
    pub(super) local: Counts,
}

#[derive(Serialize)]
pub(super) struct Split {
    from: i64,
    until: i64,
    seconds: i64,
    mine: f64,
    routable: f64,
    other: f64,
    hermes: Option<f64>,
    direct: [Option<u32>; 2],
}

impl Traffic {
    pub(super) fn recent(&self, now: i64) -> u64 {
        let end = now / BIN * BIN;
        self.local
            .range(end - 2 * BIN..end)
            .map(|(_, &count)| u64::from(count))
            .sum()
    }

    // The local auth-files response already has per-login ten-minute counters.
    // Don't drain the gateway's usage queue or keep request contents.
    pub(super) fn record(&mut self, now: i64, file: &Value) {
        self.local.retain(|&t, _| t >= now - super::HISTORY);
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
}

impl History {
    // The meter is account-wide. Estimate background spending during quiet
    // intervals and subtract that rate from active ones in the same cycle.
    pub(super) fn split(
        &self,
        current: Window,
        hermes: Option<&Counts>,
        devices: &direct::Activity,
    ) -> Option<Split> {
        let mut spend = [0.; 4];
        let mut bins = [0; 4];
        let mut from = None;
        let mut until = 0;
        let mut direct = devices.map(|d| d.map(|_| 0));
        let mut relay = (0., 0);
        for (&t, &n) in &self.traffic.local {
            let Some((a, b)) = self.pair(t, t + BIN) else {
                continue;
            };
            if (a.reset - current.reset).abs() > 60
                || (b.reset - current.reset).abs() > 60
                || b.used >= 100.
            {
                continue;
            }
            let bot = hermes.is_some_and(|h| h.contains_key(&t));
            if n > 0 && !bot {
                relay.0 += b.used - a.used;
                relay.1 += 1;
            }
            let mut mine = n > 0;
            for (device, total) in devices.iter().zip(&mut direct) {
                if let (Some(count), Some(total)) = (device.and_then(|d| d.get(&t)), total) {
                    *total += count;
                    mine = true;
                }
            }
            let active = usize::from(mine) + 2 * usize::from(bot);
            spend[active] += b.used - a.used;
            bins[active] += 1;
            from.get_or_insert(t);
            until = t + BIN;
        }
        let seconds = bins.iter().sum::<i64>() * BIN;
        let total = spend.iter().sum::<f64>();
        if bins[0] < 6 || seconds < 6 * HOUR || total < 1. || (1..6).contains(&(bins[1] + bins[3]))
        {
            return None;
        }
        // Simultaneous traffic cannot be assigned reliably. Leave it in rest.
        let above_idle =
            |points: f64, count: i64| (points - spend[0] * count as f64 / bins[0] as f64).max(0.);
        let mine = above_idle(spend[1], bins[1]);
        Some(Split {
            from: from?,
            until,
            seconds,
            mine,
            routable: above_idle(relay.0, relay.1).min(mine),
            other: total - mine,
            hermes: hermes.map(|_| above_idle(spend[2], bins[2])),
            direct,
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
    fn estimates_the_decimal_within_the_reported_point() {
        let mut meter = Decimal::default();
        // 100 units of work per point, ten a minute. The meter rounds up.
        let mut read = |minute: i64, used: f64, reset| {
            let week = Window { used, reset };
            meter.observe(minute * 60, week, |a, b| (b - a) as f64 / 6.)
        };
        assert_eq!(read(0, 0., DAY), None);
        let mut shown = 0.;
        for minute in 1..=45 {
            let real = minute as f64 / 10.;
            let value = read(minute, real.ceil(), 2 * DAY);
            // Two full points have to pass before their size is known.
            assert_eq!(value.is_some(), minute > 20, "{minute}");
            if let Some(v) = value {
                assert!((v - real).abs() < 0.11 && v >= shown, "{v} vs {real}");
                shown = v;
            }
        }
        // Heavier use than expected stops at the reported point.
        assert_eq!(read(75, 5., 2 * DAY), Some(5.));
        // After a gap, only the next tick tells where the point started.
        assert_eq!(read(300, 9., 2 * DAY), None);
        assert_eq!(read(301, 9., 2 * DAY), None);
        assert!(read(302, 10., 2 * DAY).is_some());
        assert_eq!(read(303, 100., 2 * DAY), None);
        assert_eq!(read(304, 0., 9 * DAY), None);
    }

    #[test]
    fn background_requires_covered_bins_and_subtracts_concurrent_use() {
        let meter = |i: i64| Window {
            used: i as f64 * 0.1 + (i / 2) as f64 * 0.3,
            reset: 7 * DAY,
        };
        let mut h = History {
            samples: (0..=48).map(|i| (i * BIN, meter(i))).collect(),
            ..Default::default()
        };
        let none = [None, None];
        assert!(h.split(meter(48), None, &none).is_none());
        h.traffic.local = (0..48).map(|i| (i * BIN, (i % 2) as u32)).collect();
        assert_eq!(h.traffic.recent(48 * BIN), 1);
        let split = h.split(meter(48), None, &none).unwrap();
        assert!((split.mine - 7.2).abs() < 0.001);
        assert!((split.other - 4.8).abs() < 0.001);
        let bot = Counts::from([(BIN, 1)]);
        let overlap = h.split(meter(48), Some(&bot), &none).unwrap();
        assert!(overlap.mine < split.mine);
        assert_eq!(overlap.hermes, Some(0.));
        h.traffic.local.values_mut().for_each(|n| *n = 0);
        let alone = h.split(meter(48), Some(&bot), &none).unwrap();
        assert!(alone.hermes.unwrap() > 0.);
        let main = (0..24).map(|i| ((2 * i + 1) * BIN, 3)).collect();
        let direct = [Some(&main), Some(&bot)];
        let native = h.split(meter(48), None, &direct).unwrap();
        assert_eq!(native.direct, [Some(72), Some(1)]);
        assert_eq!(native.mine, split.mine);
        assert_eq!(native.routable, 0.);
        assert_eq!(split.routable, split.mine);
        assert_eq!(
            h.split(meter(48), Some(&bot), &direct).unwrap().mine,
            overlap.mine
        );
        assert!(
            h.split(
                Window {
                    used: 0.,
                    reset: 14 * DAY
                },
                None,
                &direct
            )
            .is_none()
        );
    }

    #[test]
    fn corrects_forward_predictions_but_not_across_caps_or_resets() {
        let mut feedback = Feedback::default();
        let mut run = |t, used, reset| {
            let mut p = Pattern {
                workload: None,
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

    #[test]
    fn scores_only_mature_forecasts() {
        let p = Pattern {
            workload: None,
            daily: 24.,
            seconds: DAY,
            hourly: [1.; 24],
            weekend: None,
        };
        let mut s = Score::default();
        let mut reset = Score::default();
        let week = |used| Window {
            used,
            reset: DAY + HOUR,
        };
        for i in 0..=4 {
            s.check(i * HORIZON, week(i as f64 * 20.), &p, Some(HORIZON));
        }
        assert_eq!(s.metrics()["n"], 4);
        reset.check(DAY, week(80.), &p, None);
        reset.check(DAY + HOUR - 100, week(83.), &p, None);
        assert_eq!(reset.metrics()["last"], 2.);
        reset.check(
            DAY + HOUR,
            Window {
                used: 0.,
                reset: 8 * DAY,
            },
            &p,
            None,
        );
        assert_eq!(reset.metrics()["n"], 1);
    }
}
