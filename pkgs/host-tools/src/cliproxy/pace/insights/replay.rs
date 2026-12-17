//! Counterfactual replay. Keep metered load and external spending fixed,
//! change only where the recorded chats run. Never train the live controller.
use super::*;
use workload::{Bin, observations, plans};
type Call = (i64, u64, u64, u64);

fn trace(plans: [&History; 2], calls: &[Call]) -> Vec<Bin> {
    let mut best = vec![];
    let mut run: Vec<Bin> = vec![];
    for mut bin in observations(plans) {
        let at = bin.at;
        if run.last().is_some_and(|b| {
            b.at + BIN != at
                || (b.start[0].reset - bin.start[0].reset).abs() > 60
                || (b.start[1].reset - bin.start[1].reset).abs() > 60
        }) {
            if run.len() >= best.len() {
                best = std::mem::take(&mut run)
            }
            run.clear();
        }
        let i = calls.partition_point(|c| c.0 < at);
        let j = calls.partition_point(|c| c.0 < at + BIN);
        bin.calls = calls[i..j].to_vec();
        run.push(bin);
    }
    if run.len() >= best.len() { run } else { best }
}

struct Scenario {
    start: [Window; 2],
    ratio: f64,
    cost: [f64; 2],
}

fn simulate(trace: &[Bin], s: &Scenario, mode: Routing, allow_move: bool) -> Result<Value> {
    let mut plans = s.start.map(|w| Limits {
        weekly: Some(w),
        ..Default::default()
    });
    let mut pins = BTreeMap::<u64, (usize, i64)>::new();
    let mut moves = 0;
    let mut transfers = 0;
    let mut cold = 0;
    let mut capped = 0;
    let mut missed = 0.;
    let mut early = 0;
    let mut empty_before_reset = [None; 2];
    let mut history = History::default();
    let mut observed = vec![];
    let mut previous = [0_u32; 2];
    let mut recent = [0_u32; 2];
    let mut quiet = (0., 0_u32);
    let mut peak_buffer = 0_f64;
    let mut routed = [0.; 2];
    let weights = [1., s.ratio];
    let mut last_move = None;
    for b in trace {
        let t = b.at;
        // The controller sees only preceding simulated outcomes, never the
        // saved end-of-trace forecast, session calibration or error scores.
        let start = [plans[0].current_week(t)?, plans[1].current_week(t)?];
        let mut pattern = history.observe(t, start[0]);
        if let Some(p) = pattern.as_mut() {
            let calls = previous.iter().chain(&recent).sum::<u32>();
            let pinned = (calls > 0).then(|| (previous[0] + recent[0]) as f64 / calls as f64);
            p.workload = Workload::learn(
                &observed,
                t,
                s.ratio,
                (s.cost[1] > 0.).then_some(s.cost[1]),
                pinned,
            );
            if let Some(load) = &p.workload {
                peak_buffer = peak_buffer.max(load.extra(t));
            }
        }
        previous = recent;
        recent = [0; 2];
        let mut mine = 0.;
        let mut external = [0.; 2];
        for i in 0..2 {
            let p = &mut plans[i];
            if p.session.is_some_and(|w| w.reset <= t) {
                p.session = None;
            }
            let personal = if !b.active[i] {
                0.
            } else if i == 0 {
                (b.spend[i] - quiet.0 / quiet.1.max(1) as f64).max(0.)
            } else {
                b.spend[i]
            };
            mine += personal * weights[i];
            external[i] = b.spend[i] - personal;
        }
        if !b.active[0] && b.start[0].used + b.spend[0] < 100. {
            quiet.0 += b.spend[0];
            quiet.1 += 1;
        }
        let decision = decide(mode, &plans[1], &plans[0], t, pattern.as_ref())?;
        let priority = usize::from(
            decision.choice > 0 || (decision.choice == 0 && start[1].reset <= start[0].reset),
        );
        for i in 0..2 {
            consume(&mut plans[i], external[i], s.cost[i], t);
        }
        // Without session metadata, use the policy for new chats but do not
        // invent a binding, a migration or a cache rewrite.
        let fallback = [(t, 0, u64::MAX, 0)];
        let calls = if b.calls.is_empty() {
            &fallback[..]
        } else {
            &b.calls
        };
        for &(at, id, bytes, read) in calls {
            let ready = [
                plans[0].available(t)?.is_some(),
                plans[1].available(t)?.is_some(),
            ];
            let mut work = mine / calls.len() as f64;
            if !ready[0] && !ready[1] {
                missed += work;
                continue;
            }
            let pin = pins
                .get(&id)
                .filter(|(_, last)| at - last < HOUR)
                .map(|&(i, _)| i);
            let default = if !ready[0] {
                1
            } else if !ready[1] {
                0
            } else {
                priority
            };
            let mut dest = pin.filter(|&i| ready[i]).unwrap_or(default);
            if allow_move
                && dest != default
                && decision.move_by.is_some()
                && last_move != Some(t)
                && bytes <= 256 * 1024
            {
                dest = default;
                last_move = Some(t);
                transfers += 1;
            }
            if id != 0 || mine > 0. {
                recent[dest] += 1;
            }
            if id != 0 {
                if pin.is_some_and(|i| i != dest) {
                    moves += 1;
                    cold += read;
                }
                pins.insert(id, (dest, at));
            }
            for i in [dest, 1 - dest] {
                if work <= 0. {
                    break;
                }
                let used = consume(&mut plans[i], work / weights[i], s.cost[i], t);
                routed[i] += used;
                work -= used * weights[i];
            }
            if work > 1e-9 {
                missed += work;
            }
        }
        let ultra = plans[0].current_week(t)?;
        observed.push(Bin {
            at: t,
            start,
            spend: [
                ultra.used - start[0].used,
                plans[1].weekly.unwrap().used - start[1].used,
            ],
            active: recent.map(|n| n > 0),
            calls: vec![],
        });
        for (i, p) in plans.iter().enumerate() {
            let w = p.current_week(t)?;
            if start[i].used < 100. && w.used >= 100. {
                empty_before_reset[i] = Some((w.reset - t - BIN).max(0));
            }
        }
        if ultra.used >= 100. {
            early = early.max((ultra.reset - PACED_LEAD - t - BIN).max(0))
        }
        if plans[0].available(t)?.is_none() && plans[1].available(t)?.is_none() {
            capped += BIN
        }
    }
    let end = trace.last().unwrap().at + BIN;
    let remaining = plans.map(|p| 100. - p.weekly.unwrap().used);
    Ok(
        json!({"mode":mode,"transferEnabled":allow_move,"remaining":remaining,
        "unusedUltraAtReset":(end==s.start[0].reset).then_some(remaining[0]),
        "earlySeconds":early,"emptyBeforeResetSeconds":empty_before_reset,
        "bothLimitedSeconds":capped,"unservedUltraPoints":missed,
        "personalPoints":routed,"moves":moves,"voluntary":transfers,"cacheReadsAtRisk":cold,
        "peakEmergency":peak_buffer,"accuracy":history.feedback.accuracy()}),
    )
}

fn consume(p: &mut Limits, amount: f64, cost: f64, t: i64) -> f64 {
    let week = p.weekly.as_mut().unwrap();
    let mut used = amount.min(100. - week.used);
    if used > 0. && cost > 0. {
        let window = p.session.get_or_insert(Window {
            used: 0.,
            reset: t + 5 * HOUR,
        });
        used = used.min((100. - window.used) / cost);
        window.used = (window.used + used * cost).min(100.);
    }
    week.used = (week.used + used).min(100.);
    used
}

fn compare(trace: &[Bin], s: Scenario) -> Result<Value> {
    let mut results = vec![];
    for mode in [
        Routing::MaxFirst,
        Routing::UltraFirst,
        Routing::SoonestReset,
        Routing::PacedReset,
    ] {
        results.push(simulate(trace, &s, mode, false)?);
    }
    results.push(simulate(trace, &s, Routing::PacedReset, true)?);
    Ok(
        json!({"from":trace[0].at,"until":trace.last().unwrap().at+BIN,
        "calls":trace.iter().map(|b|b.calls.len()).sum::<usize>(),
        "start":s.start,"fiveHourCost":s.cost,"results":results}),
    )
}

pub(super) fn run(
    history: &BTreeMap<String, History>,
    events: &[Event],
    path: Option<&Path>,
) -> Result<Value> {
    let (u, m) = plans(history)?;
    let mut calls: Vec<Call> = if let Some(path) = path {
        serde_json::from_reader(fs::File::open(path)?)?
    } else {
        events
            .iter()
            .filter(|e| {
                !e.failed && [account_id(u.0), account_id(m.0)].contains(&e.account.as_str())
            })
            .filter_map(|e| {
                Some((
                    e.at,
                    u64::from_str_radix(e.session.as_deref()?, 16).ok()?,
                    e.bytes,
                    e.read,
                ))
            })
            .collect()
    };
    calls.sort_by_key(|c| c.0);
    let trace = trace([u.1, m.1], &calls);
    if trace.len() < 6 {
        return Ok(json!({"unavailable":"less than one continuous hour of paired readings"}));
    }
    // Unknown historical calibration must not come from a later reading.
    let ratio = 0.5;
    let recorded = compare(
        &trace,
        Scenario {
            start: trace[0].start,
            ratio,
            cost: [0.; 2],
        },
    )?;
    let tail = &trace[trace.len().saturating_sub(144)..];
    let end = tail.last().unwrap().at + BIN;
    let mut stress = vec![];
    // A partial day cannot stand in for the final 24 hours.
    for max_cost in [10., 15., 20.] {
        if tail.len() < 144 {
            break;
        }
        let start = [
            Window {
                used: 88.,
                reset: end,
            },
            Window {
                used: 70.,
                reset: end + 2 * DAY,
            },
        ];
        stress.push(compare(
            tail,
            Scenario {
                start,
                ratio,
                cost: [0., max_cost],
            },
        )?);
    }
    Ok(
        json!({"order":["Ultra","Max"],"maxPerUltra":ratio,"recordedLoad":recorded,"lastDayScenarios":stress}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiring_surplus_moves_only_one_small_pinned_chat() -> Result<()> {
        let s = Scenario {
            start: [
                Window {
                    used: 96.8,
                    reset: 10 * HOUR,
                },
                Window {
                    used: 0.,
                    reset: DAY,
                },
            ],
            ratio: 0.5,
            cost: [0.; 2],
        };
        let bin = |at, bytes| Bin {
            at,
            start: s.start,
            spend: [0., 0.1],
            active: [false, true],
            calls: vec![(at, 1, bytes, 300), (at + 1, 2, bytes, 200)],
        };
        // Build six hours of paired history. Both chats start on Max while
        // Ultra is behind pace, then stay pinned until its last two hours.
        let mut trace: Vec<_> = (0..=48).map(|i| bin(i * BIN, 100)).collect();
        let moved = simulate(&trace, &s, Routing::PacedReset, true)?;
        assert_eq!(moved["voluntary"], 1);
        assert_eq!(moved["cacheReadsAtRisk"], 300);
        assert_eq!(
            simulate(&trace, &s, Routing::PacedReset, false)?["moves"],
            0
        );
        trace[48] = bin(48 * BIN, 300_000);
        assert_eq!(simulate(&trace, &s, Routing::PacedReset, true)?["moves"], 0);
        Ok(())
    }

    #[test]
    fn exhausted_plans_record_unserved_load_in_ultra_units() -> Result<()> {
        let s = Scenario {
            start: [Window {
                used: 100.,
                reset: DAY,
            }; 2],
            ratio: 0.5,
            cost: [0.; 2],
        };
        let trace = [Bin {
            at: 0,
            start: s.start,
            spend: [1., 2.],
            active: [true; 2],
            calls: vec![],
        }];
        let row = simulate(&trace, &s, Routing::PacedReset, true)?;
        assert_eq!(row["bothLimitedSeconds"], BIN);
        assert_eq!(row["unservedUltraPoints"], 2.);
        assert_eq!(row["moves"], 0);
        Ok(())
    }
}
