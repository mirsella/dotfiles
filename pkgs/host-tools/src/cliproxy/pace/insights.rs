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
    let id =
        account_digest(&account["oauthAccount"]["emailAddress"]).context("missing Hermes login")?;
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
        &json!({"checked":Utc::now().timestamp(), "account":id, "bins":bins}),
    )?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o640))?;
    Ok(())
}

pub(super) fn hermes_bins(file: &Value, now: i64) -> Result<Option<Counts>> {
    let data: Value = util::load_json(Path::new(BOT))?;
    let id = account_digest(&file["email"]).context("missing Claude email")?;
    ensure!(
        (0..600).contains(&(now - data["checked"].as_i64().unwrap_or_default())),
        "missing or stale export"
    );
    if data["account"] != id {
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
    let state = json!({"mode":mode,"linkedPriority":priority,"reason":reason,"transfer":transfer});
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

    // OpenAI counts cached tokens inside the input. With these weights, points on
    // its weekly meter took the most even amounts of work.
    fn openai_work(&self) -> f64 {
        self.input.saturating_sub(self.read) as f64
            + self.output as f64 * 6.
            + self.read as f64 * 0.05
    }
}

fn events(dir: &Path, now: i64, horizon: i64) -> Result<Vec<Event>> {
    // Collection reads recent events and prunes expired logs. The diagnostic
    // command is the only consumer of the full sorted timeline.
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
            if horizon < HISTORY && day < (now - HISTORY) / DAY {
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

pub(super) fn enrich(
    dir: &Path,
    rows: &mut [Value],
    keys: &[Option<String>],
    history: &mut BTreeMap<String, History>,
    now: i64,
) -> Result<()> {
    let log = events(dir, now, 2 * HOUR)?;
    for (row, key) in rows.iter_mut().zip(keys) {
        if row["provider"] == "OpenAI"
            && let Some(key) = key
            && let Some(h) = history.get_mut(key)
            && let Ok(week) = Window::deserialize(&row["limits"]["weekly"])
        {
            row["estimated"] = json!(h.decimal.observe(now, week, |from, to| {
                log.iter()
                    .filter(|e| {
                        !e.failed && e.account == account_id(key) && from < e.at && e.at <= to
                    })
                    .map(Event::openai_work)
                    .sum()
            }));
        }
        if let Some(key) = key
            && let Some(h) = history.get(key)
            && let Some(active) = sessions(&log, key, h, now)
        {
            row["activeSessions"] = active;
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
        .filter_map(|h| {
            let mut accuracy = h.feedback.accuracy();
            accuracy["weekly"] = h.weekly.report();
            Some((h.plan.as_deref()?, accuracy))
        })
        .collect();
    let replay = replay::run(&history, &log, calls)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"scope":"Predator",
        "decisions":decisions,"activity":telemetry(&log,&history),"forecast":accuracy,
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
