//! Compare a forecast made a day earlier with the first observed weekly cap.
//! Keep the observation interval: the meter cannot tell when a request hit it.
use super::*;
use std::process::{Command, Stdio};

#[derive(Serialize, Deserialize)]
struct Prediction {
    at: i64,
    empty: Option<i64>, // None means forecast to last through reset.
    mode: Routing,
}

#[derive(Serialize, Deserialize)]
struct Cycle {
    reset: i64,
    target: i64,
    last_available: Option<i64>,
    first_empty: Option<i64>,
    remaining: f64,
    forecast: Option<Prediction>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Tracker {
    current: Option<Cycle>,
    pending: Vec<Prediction>,
    completed: Vec<Cycle>,
}

impl Cycle {
    fn observed(&self) -> Option<i64> {
        let last = self.last_available?;
        self.first_empty
            .filter(|&t| (1..=BIN).contains(&(t - last)))
    }

    fn result(&self) -> Value {
        let empty = self.observed();
        let predicted = self.forecast.as_ref().and_then(|p| p.empty);
        json!({"reset":self.reset,"target":self.target,"lastAvailable":self.last_available,
            "firstEmpty":self.first_empty,"remaining":self.remaining,"forecast":self.forecast,
            "targetError":empty.map(|t|t-self.target),
            "forecastError":empty.zip(predicted).map(|(t,p)|t-p)})
    }
}

impl Tracker {
    fn observe(&mut self, now: i64, week: Window, forecast: Option<Prediction>) {
        if let Some(mut old) = self.current.take_if(|c| (c.reset - week.reset).abs() > 60) {
            if now >= old.reset {
                if old.first_empty.is_none()
                    && old.last_available.is_some_and(|t| old.reset - t <= BIN)
                {
                    old.forecast = Self::select(&mut self.pending, old.reset);
                }
                self.completed.push(old);
                if self.completed.len() > 12 {
                    self.completed.remove(0);
                }
            } else {
                eprintln!(
                    "Pace: weekly reset moved before refill; discarding unfinished comparison"
                );
            }
            self.pending.clear();
        }
        let cycle = self.current.get_or_insert_with(|| Cycle {
            reset: week.reset,
            target: week.reset - PACED_LEAD,
            last_available: None,
            first_empty: None,
            remaining: 0.,
            forecast: None,
        });
        // Freeze the comparison at first exhaustion, even if later readings
        // round the reset timestamp a second differently.
        if cycle.first_empty.is_some() && week.used >= 100. {
            return;
        }
        cycle.reset = week.reset;
        cycle.target = week.reset - PACED_LEAD;
        cycle.remaining = 100. - week.used;
        if week.used < 100. {
            if cycle.first_empty.take().is_some() {
                // A corrected meter invalidates the apparent cap.
                self.pending.clear();
                cycle.forecast = None;
            }
            cycle.last_available = Some(now);
            if let Some(prediction) = forecast
                && self.pending.last().is_none_or(|p| now - p.at >= HOUR)
            {
                self.pending.push(prediction);
            }
        } else {
            cycle.first_empty = Some(now);
            if cycle.observed().is_some() {
                cycle.forecast = Self::select(&mut self.pending, now);
            }
            self.pending.clear();
        }
        self.pending.retain(|p| p.at >= now - DAY - HOUR - BIN);
    }

    fn select(pending: &mut Vec<Prediction>, end: i64) -> Option<Prediction> {
        // Keep the most recent forecast made at least 24h before depletion
        // (or reset). Never substitute a prediction made after seeing the cap.
        pending
            .drain(..)
            .rev()
            .find(|p| (DAY..=DAY + HOUR + BIN).contains(&(end - p.at)))
    }

    fn summary(&self) -> Value {
        let mut errors: Vec<_> = self
            .completed
            .iter()
            .filter_map(|c| {
                let error = c.observed()? - c.forecast.as_ref()?.empty?;
                Some(error.abs())
            })
            .collect();
        errors.sort_unstable();
        let n = errors.len();
        let last = self
            .current
            .as_ref()
            .filter(|c| c.first_empty.is_some())
            .or(self.completed.last());
        json!({"last": last.map(Cycle::result), "checks":n,
            "p80":(n>=4).then(|| errors[(n*4).div_ceil(5)-1])})
    }

    pub(super) fn report(&self) -> Value {
        let mut report = self.summary();
        report["completed"] = json!(self.completed.iter().map(Cycle::result).collect::<Vec<_>>());
        report["latestPrediction"] = json!(self.pending.last());
        report
    }
}

#[derive(Deserialize)]
struct Projection {
    empty: Option<f64>,
}

fn project(rows: &[Value], now: i64, mode: Routing) -> Result<Vec<Option<Projection>>> {
    #[derive(Serialize)]
    struct Report<'a> {
        accounts: &'a [Value],
        routing: Routing,
        checked: i64,
    }
    let mut child = Command::new(std::env::var("PACE_QJS")?)
        .arg("--std")
        .arg(std::env::var("PACE_FORECAST")?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let sent = serde_json::to_writer(
        child.stdin.take().unwrap(),
        &Report {
            accounts: rows,
            routing: mode,
            checked: now,
        },
    );
    let result = child.wait_with_output()?;
    ensure!(result.status.success(), "forecast exited {}", result.status);
    sent?;
    let values: Vec<Option<Projection>> = serde_json::from_slice(&result.stdout)?;
    ensure!(
        values.len() == rows.len(),
        "forecast/account count mismatch"
    );
    Ok(values)
}

pub(super) fn record(
    rows: &mut [Value],
    keys: &[Option<String>],
    history: &mut BTreeMap<String, History>,
    now: i64,
    mode: Routing,
) {
    let forecasts = project(rows, now, mode).unwrap_or_else(|e| {
        eprintln!("Pace: recording weekly readings without predictions: {e:#}");
        rows.iter().map(|_| None).collect()
    });
    for ((row, key), forecast) in rows.iter_mut().zip(keys).zip(forecasts) {
        let Some(h) = key.as_ref().and_then(|k| history.get_mut(k)) else {
            continue;
        };
        let Ok(week) = Window::deserialize(&row["limits"]["weekly"]) else {
            continue;
        };
        // The forecast then covers the balance until the banked reset, not the week.
        let banked = Limits::deserialize(&row["limits"]).is_ok_and(|l| l.refill(now).is_some());
        let prediction = forecast.filter(|_| !banked).map(|p| Prediction {
            at: now,
            empty: p.empty.map(|t| t.round() as i64),
            mode,
        });
        if row["measured"] == now {
            h.weekly.observe(now, week, prediction);
        }
        row["accuracy"]["weekly"] = h.weekly.summary();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(used: f64, reset: i64) -> Window {
        Window { used, reset }
    }

    #[test]
    fn scores_a_prior_prediction_once_and_keeps_real_reset_separate() {
        let mut tracker = Tracker::default();
        let reset = 7 * DAY;
        let empty = reset - 1200;
        for at in [empty - DAY, empty - 300] {
            tracker.observe(
                at,
                reading(99., reset),
                Some(Prediction {
                    at,
                    empty: Some(at + DAY - 1800),
                    mode: Routing::PacedReset,
                }),
            );
        }
        tracker.observe(empty, reading(100., reset), None);
        tracker.observe(empty + 300, reading(100., reset + 1), None);
        let mut restored: Tracker = serde_json::from_value(json!(tracker)).unwrap();
        restored.observe(reset + 5, reading(0., reset + 7 * DAY), None);
        let summary = restored.summary();
        assert_eq!(summary["checks"], 1);
        assert_eq!(summary["last"]["targetError"], -300);
        assert_eq!(summary["last"]["forecastError"], 1800);
        assert_eq!(summary["last"]["firstEmpty"], empty);
    }

    #[test]
    fn skips_unobserved_caps_and_preserves_a_balance_at_refill() {
        let mut tracker = Tracker::default();
        tracker.observe(0, reading(100., DAY), None);
        assert!(tracker.summary()["last"]["targetError"].is_null());
        tracker.observe(DAY, reading(0., 2 * DAY), None);
        tracker.observe(DAY + HOUR, reading(100., 2 * DAY), None);
        assert!(tracker.summary()["last"]["targetError"].is_null());
        tracker.observe(2 * DAY - 300, reading(98., 2 * DAY), None);
        tracker.observe(2 * DAY, reading(0., 3 * DAY), None);
        let summary = tracker.summary();
        assert_eq!(summary["last"]["remaining"], 2.);
        assert!(summary["last"]["firstEmpty"].is_null());
        assert_eq!(summary["checks"], 0);
    }
}
