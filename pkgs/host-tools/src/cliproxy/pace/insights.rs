//! Aggregate local telemetry, never prompts or raw credential/session IDs.
use super::*;
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::Path,
};

mod replay;
const BOT: &str = "/run/pace-hermes/counts.json";

pub fn hermes() -> Result<()> {
    let account: Value = util::load_json(&home()?.join(".claude.json"))?;
    let email = account["oauthAccount"]["emailAddress"]
        .as_str()
        .context("missing Hermes login")?;
    let rows = util::output(
        "sqlite3",
        &[
            "-readonly",
            "-json",
            "/var/lib/hermes/.hermes/state.db",
            "SELECT CAST(m.timestamp/600 AS INTEGER)*600 AS at, count(*) AS n
         FROM messages m JOIN sessions s ON s.id=m.session_id
         WHERE s.billing_provider LIKE 'claude-subscription-directsdk%' AND m.role='assistant'
         AND m.timestamp>=unixepoch()-604800 GROUP BY 1",
        ],
    )?;
    let bins: Vec<Value> = if rows.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(&rows)?
    };
    let path = Path::new(BOT);
    util::store_json(
        path,
        &json!({"checked":Utc::now().timestamp(),
        "account":format!("{:x}",Sha256::digest(email)), "bins":bins}),
    )?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o640))?;
    Ok(())
}

pub(super) fn hermes_bins(file: &Value, now: i64) -> Result<Option<BTreeMap<i64, u32>>> {
    let data: Value = util::load_json(Path::new(BOT))?;
    let email = file["email"].as_str().context("missing Ultra email")?;
    ensure!(
        (0..600).contains(&(now - data["checked"].as_i64().unwrap_or_default())),
        "missing or stale export"
    );
    if data["account"] != format!("{:x}", Sha256::digest(email)) {
        return Ok(None);
    }
    let mut bins = BTreeMap::new();
    for row in data["bins"].as_array().context("invalid Hermes counters")? {
        bins.insert(
            row["at"].as_i64().context("missing time")?,
            serde_json::from_value(row["n"].clone())?,
        );
    }
    Ok(Some(bins))
}

pub(super) fn decision(
    dir: &Path,
    now: i64,
    mode: Routing,
    priority: i64,
    reason: &str,
    transfer: bool,
) -> Result<()> {
    let path = dir.join("pace-decisions.json");
    let mut rows: Vec<Value> = util::load_json(&path)?;
    let state = json!({"mode":mode,"maxPriority":priority,"reason":reason,"transfer":transfer});
    if rows.last().is_some_and(|row| {
        row["state"] == state && row["at"].as_i64().is_some_and(|at| at > now - DAY)
    }) {
        return Ok(());
    }
    rows.retain(|row| row["at"].as_i64().is_some_and(|at| at >= now - HISTORY));
    rows.push(json!({"at":now,"state":state}));
    util::store_json(&path, &rows)
}

#[derive(Deserialize)]
struct Event {
    #[serde(default = "unknown_size")]
    bytes: u64,
    at: i64,
    account: String,
    session: Option<String>,
    reason: String,
    model: String,
    failed: bool,
    status: i64,
    input: u64,
    output: u64,
    read: u64,
    write: u64,
}
fn unknown_size() -> u64 {
    u64::MAX
}

impl Event {
    // Relative Claude workload, not a conversion from tokens to quota.
    fn work(&self) -> f64 {
        self.input as f64
            + self.output as f64 * 5.
            + self.read as f64 * 0.1
            + self.write as f64 * 1.25
    }
}

fn events(dir: &Path, now: i64, horizon: i64) -> Result<Vec<Event>> {
    // Calibration is limited by seven days of request counters. The detailed
    // diagnostic command is the only consumer of the full sorted timeline.
    let since = now - horizon;
    let mut result = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(day) = name.to_str().and_then(|n| {
            n.strip_prefix("pace-events-")?
                .strip_suffix(".jsonl")?
                .parse::<i64>()
                .ok()
        }) else {
            continue;
        };
        if day < since / DAY {
            if horizon == 7 * DAY && day < (now - HISTORY) / DAY {
                fs::remove_file(entry.path())?;
            }
            continue;
        }
        let mut lines = BufReader::new(fs::File::open(entry.path())?)
            .lines()
            .peekable();
        while let Some(line) = lines.next() {
            let event: Event = match serde_json::from_str(&line?) {
                Ok(e) => e,
                Err(e) if lines.peek().is_none() && day == now / DAY && e.is_eof() => break,
                Err(e) => return Err(e.into()),
            };
            if (since..=now).contains(&event.at) {
                result.push(event);
            }
        }
    }
    if horizon == HISTORY {
        result.sort_by_key(|e| e.at);
    }
    Ok(result)
}

fn account_id(key: &str) -> &str {
    key.split_once(':').map_or("", |(_, id)| id)
}

// Estimate the share of the last metered hour still running. Use token
// weights only within one account; its quota delta supplies the scale.
fn sessions(log: &[Event], key: &str, history: &History, now: i64) -> Option<Value> {
    let mut total = 0.;
    let mut recent = BTreeMap::new();
    for e in log.iter().filter(|e| {
        !e.failed
            && e.account == account_id(key)
            && (now - HOUR..=now).contains(&e.at)
            && e.work() > 0.
    }) {
        total += e.work();
        if e.at < now - 1200 {
            continue;
        }
        if let Some(id) = e.session.as_deref().filter(|s| !s.is_empty()) {
            let entry = recent.entry(id).or_insert((0, 0, 0.));
            entry.0 += 1;
            entry.1 = entry.1.max(e.at);
            entry.2 += e.work();
        }
    }
    recent.retain(|_, (count, last, _)| *count >= 2 && *last >= now - 300);
    if recent.is_empty() {
        return None;
    }
    let work = recent.values().map(|(_, _, w)| w).sum::<f64>();
    let rate = history.pair(now - HOUR, now).and_then(|(a, b)| {
        // Avoid attributing a whole hour of spending to a partly recorded
        // stream when event capture starts mid-hour.
        let covered = log
            .iter()
            .any(|e| !e.failed && e.account == account_id(key) && e.at <= now - HOUR);
        (covered && b.used < 100. && b.used > a.used).then(|| (b.used - a.used) * work / total * 3.)
    });
    Some(json!({"count":recent.len(),"hourly":rate,"at":now}))
}

// Only compare single-model hours with metered consumption, no reset, cap,
// or missing telemetry. Median dampens shared bursts.
fn costs(events: &[Event], key: &str, h: &History) -> BTreeMap<String, Vec<f64>> {
    let mut hours: BTreeMap<i64, Vec<&Event>> = BTreeMap::new();
    for e in events
        .iter()
        .filter(|e| !e.failed && e.account == account_id(key))
    {
        hours.entry(e.at / HOUR * HOUR).or_default().push(e);
    }
    let mut rates = BTreeMap::new();
    for (t, calls) in hours {
        let model = &calls[0].model;
        if calls.iter().any(|e| e.model != *model || e.work() <= 0.) {
            continue;
        }
        let covered = (t..t + HOUR)
            .step_by(BIN as usize)
            .all(|b| h.traffic.local.contains_key(&b));
        if !covered {
            continue;
        }
        let Some((a, b)) = h.pair(t, t + HOUR) else {
            continue;
        };
        let spend = b.used - a.used;
        if spend < 0.5 || b.used >= 100. {
            continue;
        }
        let recorded: u32 = h.traffic.local.range(t..t + HOUR).map(|(_, n)| n).sum();
        if recorded == 0 || (calls.len() as f64 / recorded as f64 - 1.).abs() > 0.1 {
            continue;
        }
        rates
            .entry(model.clone())
            .or_insert_with(Vec::new)
            .push(calls.iter().map(|e| e.work()).sum::<f64>() / spend);
    }
    rates
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    (values[values.len() / 2] + values[(values.len() - 1) / 2]) / 2.
}

fn capacity(events: &[Event], history: &BTreeMap<String, History>) -> Result<Value> {
    let (u, m) = workload::plans(history)?;
    let mut ultra = costs(events, u.0, u.1);
    let mut max = costs(events, m.0, m.1);
    let mut estimates = vec![];
    let mut hours = 0;
    let mut best = 0;
    for (model, a) in &mut ultra {
        let Some(b) = max.get_mut(model) else {
            continue;
        };
        let n = a.len().min(b.len());
        hours += n;
        best = best.max(n);
        if n < 8 {
            continue;
        }
        let ratio = median(b) / median(a);
        if (0.25..=0.95).contains(&ratio) {
            estimates.extend(std::iter::repeat_n(ratio, n));
        }
    }
    let measured = (!estimates.is_empty()).then(|| median(&mut estimates));
    Ok(json!({"matchedHours":hours,"bestModelHours":best,"maxPerUltra":measured,"assumption":0.5}))
}

pub(super) fn enrich(
    dir: &Path,
    rows: &mut [Value],
    keys: &[Option<String>],
    history: &BTreeMap<String, History>,
    now: i64,
) -> Result<()> {
    let path = dir.join("pace-capacity.json");
    let mut cached: Value = util::load_json(&path)?;
    let calibrate = cached["keys"] != json!(keys)
        || cached["estimate"]["bestModelHours"].is_null()
        || !(0..HOUR).contains(&(now - cached["at"].as_i64().unwrap_or_default()));
    let log = events(dir, now, if calibrate { 7 * DAY } else { 2 * HOUR })?;
    for (row, key) in rows.iter_mut().zip(keys) {
        if let Some(key) = key
            && let Some(h) = history.get(key)
            && let Some(active) = sessions(&log, key, h, now)
        {
            row["activeSessions"] = active;
        }
    }
    if calibrate {
        if workload::plans(history).is_err() {
            return Ok(());
        }
        let estimate = capacity(&log, history)?;
        cached = json!({"keys":keys,"at":now,"estimate":estimate});
        util::store_json(&path, &cached)?;
    }
    if let Some(max) = rows.iter_mut().find(|r| r["plan"] == "Max") {
        max["calibrationHours"] = cached["estimate"]["bestModelHours"].take();
        if let Some(value) = cached["estimate"]["maxPerUltra"].as_f64() {
            max["capacity"] = json!(value);
        }
    }
    Ok(())
}

fn telemetry(events: &[Event], history: &BTreeMap<String, History>) -> Value {
    let mut counts = BTreeMap::<String, u64>::new();
    let mut last = BTreeMap::new();
    let mut moves = vec![];
    let mut recent = std::collections::VecDeque::new();
    for e in events {
        let Some(plan) = history
            .iter()
            .find(|(k, _)| account_id(k) == e.account)
            .and_then(|(_, h)| h.plan.as_deref())
        else {
            continue;
        };
        *counts.entry(format!("{plan}:{}", e.reason)).or_default() += 1;
        let row =
            json!({"at":e.at,"plan":plan,"reason":e.reason,"error":e.failed.then_some(e.status)});
        if recent.len() == 30 {
            recent.pop_front();
        }
        recent.push_back(row);
        if e.failed {
            continue;
        }
        let previous = e
            .session
            .as_ref()
            .and_then(|s| last.insert((s, &e.model), (plan, e)));
        let before = previous
            .filter(|(p, old)| *p != plan && e.at - old.at <= HOUR)
            .map(|(_, old)| old);
        if e.reason == "transfer" || before.is_some() {
            moves.push(json!({"at":e.at,"plan":plan,"reason":e.reason,
                "read":e.read,"write":e.write,"previousRead":before.map(|b|b.read),
                "extraWriteEstimate":before.map(|b|e.write.saturating_sub(b.write))}));
        }
    }
    json!({"requests":counts,"recent":recent,"moves":moves})
}

pub fn report(calls: Option<&Path>) -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let history: BTreeMap<String, History> = util::load_json(&dir.join("pace-history.json"))?;
    key(&util::read(dir.join("keys.env"))?, "CLIPROXY_LAPTOP_KEY=")
        .context("run insights as cliproxy on Predator")?;
    let log = events(&dir, Utc::now().timestamp(), HISTORY)?;
    let decisions: Vec<Value> = util::load_json(&dir.join("pace-decisions.json"))?;
    let accuracy: BTreeMap<_, _> = history
        .values()
        .filter_map(|h| Some((h.plan.as_deref()?, h.feedback.accuracy())))
        .collect();
    let cap = capacity(&log, &history)?;
    let replay = replay::run(&history, &log, calls)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"scope":"Predator",
        "decisions":decisions,"activity":telemetry(&log,&history),"capacity":cap,"forecast":accuracy,
        "replay":replay}))?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(account: &str, at: i64, input: u64) -> Event {
        Event {
            account: account.into(),
            at,
            input,
            session: Some("abc".into()),
            model: "opus".into(),
            failed: false,
            status: 0,
            read: 100,
            write: 0,
            output: 0,
            bytes: 1200,
            reason: "priority".into(),
        }
    }

    #[test]
    fn active_turns_exclude_idle_failed_and_single_calls() {
        let mut h = History::default();
        h.samples = vec![
            (
                0,
                Window {
                    used: 10.,
                    reset: DAY,
                },
            ),
            (
                HOUR,
                Window {
                    used: 12.,
                    reset: DAY,
                },
            ),
        ];
        let mut log = vec![
            activity("a", 0, 90),
            activity("a", 3400, 90),
            activity("a", 3550, 90),
        ];
        for (at, id) in [(3000, "idle"), (3100, "idle"), (3500, "new"), (3550, "new")] {
            let mut e = activity("a", at, 90);
            e.session = Some(id.into());
            e.failed = at == 3550;
            log.push(e);
        }
        let active = sessions(&log, "1:a", &h, HOUR).unwrap();
        assert_eq!(active["count"], 1);
        assert_eq!(active["hourly"], 2.);
        h.samples[1].1.reset += 7 * DAY;
        assert!(sessions(&log, "1:a", &h, HOUR).unwrap()["hourly"].is_null());
        assert!(sessions(&log, "1:a", &h, HOUR + 301).is_none());
    }

    #[test]
    fn calibration_needs_matched_models_and_complete_activity() -> Result<()> {
        let mut history = BTreeMap::new();
        let mut calls = vec![];
        for (plan, input) in [("Ultra", 990), ("Max", 590)] {
            let mut h = History {
                plan: Some(plan.into()),
                ..Default::default()
            };
            for i in 0..=8 {
                h.samples.push((
                    i * HOUR,
                    Window {
                        used: i as f64,
                        reset: 7 * DAY,
                    },
                ));
                if i < 8 {
                    for j in 0..6 {
                        h.traffic
                            .local
                            .insert(i * HOUR + j * 600, u32::from(j == 0));
                    }
                    calls.push(activity(plan, i * HOUR + 1, input));
                }
            }
            history.insert(format!("key:{plan}"), h);
        }
        assert_eq!(capacity(&calls, &history)?["maxPerUltra"], 0.6);
        history
            .get_mut("key:Max")
            .unwrap()
            .traffic
            .local
            .remove(&BIN);
        assert!(capacity(&calls, &history)?["maxPerUltra"].is_null());
        history
            .get_mut("key:Max")
            .unwrap()
            .traffic
            .local
            .insert(BIN, 0);
        calls[0].model = "sonnet".into();
        assert!(capacity(&calls, &history)?["maxPerUltra"].is_null());
        Ok(())
    }

    #[test]
    fn only_successful_changes_of_a_warm_session_count_as_migrations() {
        let mut history = BTreeMap::new();
        for plan in ["Ultra", "Max"] {
            history.insert(
                format!("key:{plan}"),
                History {
                    plan: Some(plan.into()),
                    ..Default::default()
                },
            );
        }
        let mut calls = [
            activity("Max", 1, 50),
            activity("Ultra", 2, 20),
            activity("Ultra", 3, 10),
            activity("Max", 2 * HOUR, 30),
        ];
        calls[0].write = 10;
        calls[1].failed = true;
        calls[2].write = 60;
        let result = telemetry(&calls, &history);
        let moves = result["moves"].as_array().unwrap();
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0]["extraWriteEstimate"], 50);
        assert_eq!(moves[0]["at"], 3);
    }
}
