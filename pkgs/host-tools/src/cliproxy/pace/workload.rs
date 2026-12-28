//! Learn personal demand in Ultra points, independent of which login
//! happened to serve it. Never treat missing counters as quiet time.
//! "Ultra" and "Max" are the two roles assigned by `plans`.
use super::*;

type Plan<'a> = (&'a String, &'a History);

pub(super) fn plans(history: &BTreeMap<String, History>) -> Result<(Plan<'_>, Plan<'_>)> {
    let mut claude = history.iter().filter(|(_, h)| h.profile.is_some());
    let (Some(a), Some(b), None) = (claude.next(), claude.next(), claude.next()) else {
        bail!("the Claude policy needs the history of two subscriptions");
    };
    ensure!(price(a.1) > 0 && price(b.1) > 0, "unknown Claude plan");
    let role = |h: &History| (h.windowed, price(h));
    Ok(if comes_first(role(a.1), role(b.1)) {
        (a, b)
    } else {
        (b, a)
    })
}

fn price(history: &History) -> u64 {
    CLAUDE_PLANS
        .iter()
        .find(|(_, plan, _)| history.plan.as_deref() == Some(*plan))
        .map_or(0, |p| p.2)
}

// One Max point in Ultra points, from the plans' relative quotas. Don't measure
// it from gateway traffic: other people and machines also spend these accounts.
pub(super) fn share(ultra: &History, max: &History) -> f64 {
    price(max) as f64 / price(ultra) as f64
}

pub(super) struct Bin {
    pub(super) at: i64,
    pub(super) start: [Window; 2],
    pub(super) spend: [f64; 2],
    pub(super) active: [bool; 2],
    // Only replay populates individual calls.
    pub(super) calls: Vec<(i64, u64, u64, u64)>,
}

// Both plans must have a complete counter and meter pair for the same interval.
pub(super) fn observations(plans: [&History; 2]) -> Vec<Bin> {
    plans[0]
        .traffic
        .local
        .keys()
        .filter_map(|&at| {
            let load = |h: &History| {
                let (a, b) = h.pair(at, at + BIN)?;
                Some((a, b.used - a.used, *h.traffic.local.get(&at)? > 0))
            };
            let (u, du, ua) = load(plans[0])?;
            let (m, dm, ma) = load(plans[1])?;
            Some(Bin {
                at,
                start: [u, m],
                spend: [du, dm],
                active: [ua, ma],
                calls: vec![],
            })
        })
        .collect()
}

impl Limits {
    fn projected_session(&self, now: i64) -> Window {
        self.session.filter(|w| w.reset > now).unwrap_or(Window {
            used: 0.,
            reset: now + 5 * HOUR,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Workload {
    mine: [f64; 24],
    external: [f64; 24],
    #[serde(default)]
    fixed_max: [f64; 24],
    pub(super) ratio: f64,
    // Ultra's share of recent calls. Silence is not evidence of Max chats.
    pinned: Option<f64>,
    cost: Option<f64>,
    burst: f64,
    until: i64,
    #[serde(default)]
    surge: f64,
    #[serde(default)]
    observed: i64,
}

impl Workload {
    pub(super) fn learn(
        bins: &[Bin],
        ratio: f64,
        now: i64,
        cost: Option<f64>,
        pinned: Option<f64>,
    ) -> Option<Self> {
        // A capped Ultra hides outside demand. Do not infer low usage from it.
        let valid = |b: &&Bin| {
            b.at >= now - 7 * DAY && b.at + BIN <= now && b.start[0].used + b.spend[0] < 100.
        };
        let mut quiet = 0;
        let mut idle = 0.;
        let mut exposure = [0.; 24];
        let mut outside = [0.; 24];
        let mut fixed_max = [0.; 24];
        let mut personal = [0.; 24];
        let mut recent = 0.;
        let mut recent_bins = 0;
        for b in bins.iter().filter(valid).filter(|b| !b.active[0]) {
            if b.at < now - HOUR {
                quiet += 1;
                idle += b.spend[0];
            } else {
                recent += b.spend[0];
                recent_bins += 1;
            }
        }
        if quiet < 6 {
            return None;
        }
        let base = idle / quiet as f64;
        let mut covered = 0;
        let mut last = 0;
        for b in bins.iter().filter(valid) {
            let h = slot(b.at).1;
            let weight = 0.5_f64.powf((now - b.at) as f64 / (3 * DAY) as f64);
            let other = if b.active[0] {
                b.spend[0].min(base)
            } else {
                b.spend[0]
            };
            outside[h] += weight * other;
            // A complete, silent relay counter means the spend stays on
            // this login, even when Sleev identifies it as personal.
            let fixed = if b.active[1] { 0. } else { b.spend[1] };
            fixed_max[h] += weight * fixed;
            personal[h] += weight * (b.spend[0] - other + (b.spend[1] - fixed) * ratio);
            exposure[h] += weight / 6.;
            covered += 1;
            last = b.at + BIN;
        }
        if covered < 36 || now - last > 1800 {
            return None;
        }
        let profile = |usage: [f64; 24]| {
            let mean = usage.iter().sum::<f64>() / exposure.iter().sum::<f64>();
            std::array::from_fn(|h| (usage[h] + 2. * mean) / (exposure[h] + 2.))
        };
        // Require two completed, independently quiet bins. Spend the buffer
        // down over the next hour rather than extrapolating a burst all week.
        let excess = recent - base * recent_bins as f64;
        let burst = if recent_bins >= 2 && excess >= 1. {
            excess.min(5.)
        } else {
            0.
        };
        Some(Self {
            mine: profile(personal),
            external: profile(outside),
            fixed_max: profile(fixed_max),
            ratio,
            pinned,
            cost,
            burst,
            until: last + HOUR,
            surge: 0.,
            observed: now,
        })
    }

    pub(super) fn extra(&self, now: i64) -> f64 {
        self.burst * ((self.until - now) as f64 / HOUR as f64).clamp(0., 1.)
    }

    // Movable Ultra-equivalent points, then fixed points on each login.
    pub(super) fn demand(&self, mut t: i64, end: i64) -> (f64, f64, f64) {
        let (mut mine, mut external, mut fixed_max) = (0., 0., 0.);
        // Integrate only the excess over normal personal demand. Fade it
        // linearly to zero in one hour, including across a weekly refill.
        if end > t && self.surge > 0. {
            let remaining = |at: i64| {
                ((self.observed + HOUR - at) as f64 / HOUR as f64)
                    .clamp(0., 1.)
                    .powi(2)
            };
            mine = self.surge * (remaining(t) - remaining(end)) / 2.;
        }
        while t < end {
            let next = end.min(t - t.rem_euclid(HOUR) + HOUR);
            let h = slot(t).1;
            let fraction = (next - t) as f64 / HOUR as f64;
            mine += fraction * self.mine[h];
            external += fraction * self.external[h];
            fixed_max += fraction * self.fixed_max[h];
            t = next;
        }
        (mine, external, fixed_max)
    }

    pub(super) fn max_demand(&self, now: i64, end: i64) -> f64 {
        let (mine, _, fixed) = self.demand(now, end);
        mine / self.ratio + fixed
    }

    // Budget one hour of incoming and already pinned work. Extrapolating the
    // last 20 minutes' account mix over a week makes the preferred plan flip
    // every time the most recent calls land on the other account.
    pub(super) fn paced_demand(&self, now: i64, end: i64, max: &Limits) -> f64 {
        if end <= now {
            return 0.;
        }
        let (mine, external, fixed) = self.demand(now, end);
        let Some(w) = max.weekly else {
            return mine + external + self.extra(now);
        };
        let (later, _, later_fixed) = self.demand(w.reset, end);
        let room = |left: f64| left.max(0.) * self.ratio;
        let mut absorb = (mine - later).min(room(100. - w.used - (fixed - later_fixed)))
            + later.min(room(100. - later_fixed));
        if let Some(cost) = self.cost.filter(|c| *c > 0.) {
            let window = max.projected_session(now);
            let windows =
                100. - window.used + 100. * (end - window.reset).max(0) as f64 / (5 * HOUR) as f64;
            absorb = absorb.min(room(windows / cost - fixed));
        }
        // In the final hour, Max chats don't all move to Ultra immediately.
        // Budget their gradual shift using the same hourly ramp as the graph.
        let share = if end - now <= HOUR {
            (self.pinned.unwrap_or(1.) + (end - now) as f64 / (2 * HOUR) as f64).min(1.)
        } else {
            1.
        };
        let pinned = self.demand(now, end.min(now + HOUR)).0 * share;
        external + (mine - absorb).max(pinned) + self.extra(now)
    }

    // Would continuing chats alone empty a plan before its target?
    // Only move if the destination can carry the work until the first refill.
    // Max is personal: it can bridge a short gap even when behind weekly pace.
    pub(super) fn rescue(
        &self,
        now: i64,
        weeks: [Window; 2],
        max: &Limits,
        ultra_gap: f64,
    ) -> Option<usize> {
        let share = self.pinned?;
        let soon = usize::from(weeks[1].reset <= weeks[0].reset);
        for src in [soon, 1 - soon] {
            let w = weeks[src];
            let target = w.reset - PACED_LEAD;
            if target <= now || w.reset > now + 12 * HOUR {
                continue;
            }
            let (mine, other, fixed) = self.demand(now, target);
            let pinned = if src == 0 { share } else { 1. - share };
            if pinned * mine <= 0. {
                continue;
            }
            let spend = if src == 0 {
                other + self.extra(now) + mine * pinned
            } else {
                fixed + mine * pinned / self.ratio
            };
            if spend <= 100. - w.used {
                continue;
            }
            let (bridge, outside, fixed) = self.demand(now, weeks[soon].reset);
            let safe = if src == 0 {
                100. - weeks[1].used >= 2. + fixed + bridge / self.ratio
                    && self.can_move_to_max(now, weeks[soon].reset, max)
            } else {
                ultra_gap >= 2. && 100. - weeks[0].used >= 2. + bridge + outside + self.extra(now)
            };
            if safe {
                return Some(1 - src);
            }
        }
        None
    }

    // A weekly surplus cannot help if the extra work immediately hits Max's
    // five-hour cap. Until calibrated, use the observed pace guard alone.
    pub(super) fn can_move_to_max(&self, now: i64, until: i64, max: &Limits) -> bool {
        if max.max_running_fast(now) {
            return false;
        }
        let Some(cost) = self.cost else { return true };
        let window = max.projected_session(now);
        self.max_demand(now, until.min(window.reset)) * cost <= 100. - window.used
    }

    pub(super) fn has_chats(&self, plan: usize) -> bool {
        self.pinned
            .is_some_and(|share| if plan == 0 { share > 0. } else { share < 1. })
    }
}

pub(super) fn attach(
    rows: &mut [Value],
    keys: &[Option<String>],
    history: &BTreeMap<String, History>,
    now: i64,
) {
    let Ok(((ultra_key, u), (max_key, m))) = plans(history) else {
        return;
    };
    let ratio = share(u, m);
    let find = |key: &String| keys.iter().position(|k| k.as_ref() == Some(key));
    let (Some(ultra_row), Some(max_row)) = (find(ultra_key), find(max_key)) else {
        return;
    };
    let max = &rows[max_row];
    if max["unavailable"] == true {
        return;
    }
    let cost = max["sessionCost"].as_f64();
    let max_rate = max["activeSessions"]["hourly"].as_f64().unwrap_or_default() * ratio;
    let ultra = u.traffic.recent(now);
    let active = ultra + m.traffic.recent(now);
    let pinned = (active > 0).then(|| ultra as f64 / active as f64);
    let ultra = &mut rows[ultra_row];
    if ultra["hourly"].is_array()
        && let Some(mut load) = Workload::learn(&observations([u, m]), ratio, now, cost, pinned)
    {
        let hour = slot(now).1;
        let ultra_rate = ultra["activeSessions"]["hourly"]
            .as_f64()
            .unwrap_or_default();
        let mine = (ultra_rate - load.external[hour]).max(0.) + max_rate;
        load.surge = (mine - load.mine[hour]).max(0.);
        if mine > 0. {
            load.pinned = Some(1. - max_rate / mine);
        }
        ultra["workload"] = json!(load);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bins() -> Vec<Bin> {
        (0..48)
            .map(|i| Bin {
                at: i * 600,
                start: [Window {
                    used: 0.,
                    reset: DAY,
                }; 2],
                spend: [0.1, 0.2],
                active: [false, true],
                calls: vec![],
            })
            .collect()
    }

    #[test]
    fn spend_without_relay_calls_stays_on_max() {
        let now = 8 * HOUR;
        let mut data = bins();
        for b in &mut data {
            b.active[1] = false;
        }
        let load = Workload::learn(&data, 0.5, now, None, None).unwrap();
        assert_eq!(load.demand(now, now + HOUR).0, 0.);
        assert!((load.max_demand(now, now + HOUR) - 1.2).abs() < 1e-8);
    }

    #[test]
    fn moving_personal_calls_does_not_inflate_external_demand() {
        let now = 8 * HOUR;
        let mut data = bins();
        let learn = |b: &[Bin]| Workload::learn(b, 0.5, now, None, None).unwrap();
        let max = learn(&data);
        for b in &mut data[18..] {
            b.spend = [0.2, 0.];
            b.active = [true, false];
        }
        let ultra = learn(&data);
        for (a, b) in max
            .mine
            .iter()
            .chain(&max.external)
            .zip(ultra.mine.iter().chain(&ultra.external))
        {
            assert!((a - b).abs() < 1e-8);
        }
        let mut room = Limits {
            weekly: Some(Window {
                used: 0.,
                reset: DAY,
            }),
            ..Default::default()
        };
        assert!((ultra.paced_demand(now, now + 2 * HOUR, &room) - 1.8).abs() < 1e-8);
        room.weekly.as_mut().unwrap().used = 100.;
        assert!((ultra.paced_demand(now, now + 2 * HOUR, &room) - 2.4).abs() < 1e-8);
        room.weekly.as_mut().unwrap().used = 0.;
        let mut hot = ultra;
        hot.cost = Some(20.);
        room.session = Some(Window {
            used: 96.,
            reset: now + 3 * HOUR,
        });
        assert!((hot.paced_demand(now, now + 2 * HOUR, &room) - 2.3).abs() < 1e-8);
        hot.surge = 4.;
        let busy = hot.demand(now, now + 2 * HOUR).0;
        let tail = hot.demand(now + HOUR / 2, now + 2 * HOUR).0;
        hot.surge = 0.;
        assert!((busy - hot.demand(now, now + 2 * HOUR).0 - 2.).abs() < 1e-8);
        assert!((tail - hot.demand(now + HOUR / 2, now + 2 * HOUR).0 - 0.5).abs() < 1e-8);
    }

    #[test]
    fn unexplained_burst_is_temporary_and_needs_recent_paired_coverage() {
        let now = 8 * HOUR;
        let mut data = bins();
        let learn = |b: &[Bin], t| Workload::learn(b, 0.5, t, None, None);
        assert!(learn(&data[..30], now).is_none());
        assert!(learn(&data, now + 1801).is_none());
        for b in &mut data[46..] {
            b.spend[0] += 1.;
        }
        let load = learn(&data, now).unwrap();
        assert!((load.extra(now) - 2.).abs() < 1e-8);
        assert!((load.extra(now + 1800) - 1.).abs() < 1e-8);
        assert_eq!(load.extra(now + HOUR), 0.);
        for b in &mut data[46..] {
            b.active[0] = true;
        }
        assert_eq!(learn(&data, now).unwrap().extra(now), 0.);
    }

    #[test]
    fn rescue_uses_time_to_first_refill_not_a_week_of_headroom() {
        let now = 8 * HOUR;
        let mut load = Workload::learn(&bins(), 0.5, now, None, Some(1.)).unwrap();
        // 0.6 points each of personal and outside demand per hour. Ultra
        // would last four hours, two hours short of its reset.
        let u = Window {
            used: 95.2,
            reset: now + 6 * HOUR,
        };
        // 10 points is below Max's weekly pace, but covers 7.2 + 2.
        let m = Window {
            used: 90.,
            reset: now + 3 * DAY,
        };
        let mut max = Limits {
            weekly: Some(m),
            ..Default::default()
        };
        assert_eq!(load.rescue(now, [u, m], &max, -1.), Some(1));
        assert_eq!(
            load.rescue(now, [u, Window { used: 91., ..m }], &max, -1.),
            None
        );
        assert_eq!(
            load.rescue(now, [Window { used: 94., ..u }, m], &max, -1.),
            Some(1)
        );
        assert_eq!(
            load.rescue(now, [Window { used: 92., ..u }, m], &max, -1.),
            None
        );
        assert_eq!(
            load.rescue(
                now,
                [
                    Window {
                        used: 99.9,
                        reset: now + HOUR
                    },
                    m
                ],
                &max,
                -1.
            ),
            Some(1)
        );
        load.cost = Some(20.);
        max.session = Some(Window {
            used: 60.,
            reset: now + 2 * HOUR,
        });
        assert_eq!(load.rescue(now, [u, m], &max, -1.), None);
        load.pinned = None;
        assert_eq!(load.rescue(now, [m, u], &max, 5.), None);
        load.pinned = Some(0.);
        assert_eq!(load.rescue(now, [m, u], &max, 5.), Some(0));
        assert_eq!(load.rescue(now, [m, u], &max, 1.), None);
        // Max has 30 minutes of work left at 1.2 points/hour.
        let max_week = |minutes: i64| Window {
            used: 99.4,
            reset: now + minutes * 60,
        };
        assert_eq!(load.rescue(now, [m, max_week(46)], &max, 5.), Some(0));
        assert_eq!(load.rescue(now, [m, max_week(44)], &max, 5.), None);
    }

    #[test]
    fn paced_moves_only_for_a_safe_rescue_or_expiring_surplus() {
        let now = 8 * HOUR;
        let mut pattern = Pattern {
            workload: Workload::learn(&bins(), 0.5, now, None, Some(1.)),
            daily: 10.,
            hourly: [10. / 24.; 24],
            weekend: None,
            seconds: DAY,
        };
        let soon = Window {
            used: 99.,
            reset: now + 8 * HOUR,
        };
        let later = Window {
            used: 20.,
            reset: now + DAY,
        };
        let decide = |u, m, fast: bool, p: Option<&Pattern>| {
            paced_reset(
                now,
                u,
                m,
                &Limits {
                    weekly: Some(m),
                    session: fast.then_some(Window {
                        used: 90.,
                        reset: now + HOUR,
                    }),
                    ..Default::default()
                },
                p,
                [PACED_WEEK; 2],
            )
        };
        let choice = decide(soon, later, false, Some(&pattern));
        assert_eq!(choice.choice, 1);
        assert_eq!(choice.move_by, Some(soon.reset));
        assert_eq!(decide(soon, later, true, Some(&pattern)).move_by, None);
        pattern.workload.as_mut().unwrap().pinned = Some(0.);
        let choice = decide(later, soon, false, Some(&pattern));
        assert_eq!(choice.choice, -1);
        assert_eq!(choice.move_by, Some(soon.reset));
        let spare = Window {
            used: 80.,
            reset: now + 2 * HOUR,
        };
        assert!(
            decide(spare, later, false, Some(&pattern))
                .move_by
                .is_some()
        );
        assert!(decide(spare, later, false, None).move_by.is_none());
        assert!(
            decide(
                Window {
                    reset: spare.reset + 1,
                    ..spare
                },
                later,
                false,
                Some(&pattern)
            )
            .move_by
            .is_none()
        );
        // On pace, but the next hour needs 24 points and only 20 remain.
        let load = pattern.workload.as_mut().unwrap();
        load.pinned = Some(1.);
        load.cost = Some(20.);
        let max = Limits {
            weekly: Some(spare),
            session: Some(Window {
                used: 80.,
                reset: now + HOUR,
            }),
            ..Default::default()
        };
        assert!(!max.max_running_fast(now));
        assert_eq!(
            decide(later, spare, false, Some(&pattern)).move_by,
            Some(spare.reset)
        );
        assert_eq!(
            paced_reset(now, later, spare, &max, Some(&pattern), [PACED_WEEK; 2]).move_by,
            None
        );
    }
}
