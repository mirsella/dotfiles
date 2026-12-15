use super::{URL, cache, home, key, preference::Preference, util};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const DAY: i64 = 86400;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Window {
    used: f64,
    reset: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct History {
    profile: Option<(i64, String)>,
    samples: Vec<(i64, Window)>,
}

impl History {
    // A window can reset while the machine sleeps. Never interpret the drop
    // as negative consumption, or estimate across a long unobserved reset.
    fn observe(&mut self, now: i64, current: Window) -> Option<(f64, i64)> {
        self.samples
            .retain(|(at, _)| *at >= now - DAY - 900 && *at < now);
        if self.samples.last().is_none_or(|(at, _)| now - at >= 120) {
            self.samples.push((now, current));
        }
        // Grow the rate window from one hour to a day. A relink, correction,
        // or unobserved reset starts a new baseline, not a full day of downtime.
        let mut start = self.samples.first()?.0;
        let mut used = 0.0;
        let mut previous = (now, current);
        for &(a, prev) in self.samples.iter().rev() {
            let (b, next) = previous;
            if (next.reset - prev.reset).abs() <= 60 && next.used >= prev.used {
                used += next.used - prev.used;
            } else if a < prev.reset && b >= prev.reset && b - a <= 900 {
                used += next.used;
            } else {
                start = b;
                break;
            }
            previous = (a, prev);
        }
        let elapsed = now - start;
        (elapsed >= 3600).then(|| (used * DAY as f64 / elapsed as f64, elapsed))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Limits {
    weekly: Option<Window>,
    session: Option<Window>,
    scoped: BTreeMap<String, Window>,
}

impl Limits {
    fn current_week(&self, now: i64) -> Result<Window> {
        let week = self.weekly.context("missing weekly limit")?;
        ensure!(
            (0.0..=100.0).contains(&week.used)
                && week.reset > now
                && week.reset <= now + 7 * DAY + 60,
            "invalid or expired weekly limit"
        );
        Ok(week)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Routing {
    #[default]
    Auto,
    SoonestReset,
    MaxFirst,
    UltraFirst,
}

// Equal tiers delegate to CLIProxy's soonest-reset strategy. Priority
// applies only after the proxy checks session affinity and cooldowns.
fn max_priority(mode: Routing, max: &Limits, other: &Limits, now: i64) -> Result<i64> {
    let available_until = |limits: &Limits| -> Result<Option<i64>> {
        let week = limits.current_week(now)?;
        let blocked = limits
            .session
            .is_some_and(|s| s.used >= 100.0 && s.reset > now);
        Ok((week.used < 100.0 && !blocked).then_some(week.reset))
    };
    Ok(match (available_until(max)?, available_until(other)?) {
        (None, None) => 0,
        (None, Some(_)) => -1,
        (Some(a), Some(b)) if mode == Routing::Auto && b < a && b <= now + DAY => -1,
        (Some(_), Some(_)) if mode == Routing::UltraFirst => -1,
        _ => 1,
    })
}

fn claude_limits(body: &Value) -> Result<Limits> {
    let mut limits = Limits::default();
    let mut add = |name: &str, data: &Value| {
        let used = data["percent_precise"]
            .as_f64()
            .or_else(|| data["percent"].as_f64())
            .or_else(|| data["utilization"].as_f64())?;
        let reset = DateTime::parse_from_rfc3339(data["resets_at"].as_str()?)
            .ok()?
            .timestamp();
        let window = Window { used, reset };
        match name {
            "session" => limits.session = Some(window),
            "weekly_all" => limits.weekly = Some(window),
            _ => {
                limits.scoped.insert(name.to_owned(), window);
            }
        }
        Some(())
    };
    if let Some(rows) = body["limits"].as_array().filter(|v| !v.is_empty()) {
        for row in rows {
            match row["kind"].as_str() {
                Some(name @ ("session" | "weekly_all")) => {
                    add(name, row);
                }
                Some("weekly_scoped") => {
                    if let Some(name) = row["scope"]["model"]["display_name"].as_str() {
                        add(name, row);
                    }
                }
                _ => {}
            }
        }
    } else {
        for (name, field) in [
            ("weekly_all", "seven_day"),
            ("session", "five_hour"),
            ("Sonnet", "seven_day_sonnet"),
            ("Opus", "seven_day_opus"),
        ] {
            add(name, &body[field]);
        }
    }
    ensure!(limits.weekly.is_some(), "missing Claude weekly limit");
    Ok(limits)
}

fn codex_limits(body: &Value) -> Result<Limits> {
    let mut limits = Limits::default();
    for field in ["primary_window", "secondary_window"] {
        let data = &body["rate_limit"][field];
        if data.is_null() {
            continue;
        }
        let window = Window {
            used: data["used_percent"]
                .as_f64()
                .context("missing Codex usage")?,
            reset: data["reset_at"].as_i64().context("missing Codex reset")?,
        };
        // Pro accounts can have a weekly primary window and no secondary.
        match data["limit_window_seconds"].as_i64() {
            Some(604800) => limits.weekly = Some(window),
            Some(18000) => limits.session = Some(window),
            _ => {}
        }
    }
    ensure!(limits.weekly.is_some(), "missing Codex weekly limit");
    Ok(limits)
}

struct Gateway {
    agent: ureq::Agent,
    bearer: String,
}

impl Gateway {
    // Only CLIProxy substitutes the login token. Never expose it to Plasma.
    fn get(&self, index: &str, url: &str, header: &Value) -> Result<Value> {
        let response: Value = self
            .agent
            .post(format!("{URL}/v0/management/api-call"))
            .header("Authorization", &self.bearer)
            .send_json(json!({"auth_index":index, "method":"GET", "url":url, "header":header}))?
            .body_mut()
            .read_json()?;
        ensure!(
            response["status_code"] == 200,
            "quota HTTP {}",
            response["status_code"]
        );
        Ok(match response["body"].as_str() {
            Some(body) => serde_json::from_str(body)?,
            None => response["body"].clone(),
        })
    }

    fn claude(&self, index: &str, url: &str) -> Result<Value> {
        self.get(
            index,
            url,
            &json!({"Authorization":"Bearer $TOKEN$", "anthropic-beta":"oauth-2025-04-20",
            "User-Agent":"claude-cli/2.1.321 (external, cli)"}),
        )
    }

    fn claude_usage(&self, file: &Value) -> Result<Limits> {
        claude_limits(&self.claude(
            auth_index(file)?,
            "https://api.anthropic.com/api/oauth/usage",
        )?)
    }

    fn account(&self, file: &Value, history: &mut History, now: i64) -> Result<Value> {
        let (plan, price, limits) = if file["provider"] == "claude" {
            let limits = self.claude_usage(file)?;
            if history
                .profile
                .as_ref()
                .is_none_or(|(time, _)| !(0..DAY).contains(&(now - time)))
            {
                let info = self.claude(
                    auth_index(file)?,
                    "https://api.anthropic.com/api/oauth/profile",
                )?;
                let tier = info["organization"]["rate_limit_tier"]
                    .as_str()
                    .context("missing Claude tier")?;
                history.profile = Some((now, tier.to_owned()));
            }
            let (plan, price) = match history.profile.as_ref().map(|(_, s)| s.as_str()) {
                Some("default_claude_max_20x") => ("Ultra", 200),
                Some("default_claude_max_5x") => ("Max", 100),
                Some("default_claude_pro") => ("Pro", 20),
                _ => bail!("unknown Claude plan; check the weekly weight"),
            };
            (plan, price, limits)
        } else {
            let id = file["id_token"]["chatgpt_account_id"]
                .as_str()
                .context("missing ChatGPT account ID")?;
            let header = json!({"Authorization":"Bearer $TOKEN$", "Chatgpt-Account-Id":id, "User-Agent":"codex-tui/0.177.4"});
            let body = self.get(
                auth_index(file)?,
                "https://chatgpt.com/backend-api/wham/usage",
                &header,
            )?;
            let (plan, price) = match body["plan_type"].as_str() {
                Some("prolite") => ("Pro 100", 100),
                Some("pro") => ("Pro 200", 200),
                Some("plus") => ("Plus", 20),
                _ => bail!("unknown ChatGPT plan; check the weekly weight"),
            };
            (plan, price, codex_limits(&body)?)
        };
        let rate = history.observe(now, limits.current_week(now)?);
        Ok(json!({"plan":plan,"price":price,"limits":limits,
            "daily":rate.map(|r| r.0), "sampleSeconds":rate.map(|r| r.1)}))
    }
}

fn auth_index(file: &Value) -> Result<&str> {
    file["auth_index"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing CLIProxy auth index")
}

fn credentials(dir: &std::path::Path) -> Result<(Gateway, Vec<Value>)> {
    let keys = util::read(dir.join("keys.env"))?;
    let gateway = Gateway {
        agent: super::local_agent(),
        bearer: format!("Bearer {}", key(&keys, "CLIPROXY_MANAGEMENT_KEY=")?),
    };
    #[derive(Deserialize)]
    struct Auth {
        files: Vec<Value>,
    }
    let auth: Auth = gateway
        .agent
        .get(format!("{URL}/v0/management/auth-files"))
        .header("Authorization", &gateway.bearer)
        .call()?
        .body_mut()
        .read_json()?;
    Ok((gateway, auth.files))
}

fn quota_signal(file: &Value, period: &str, now: i64) -> Option<Window> {
    let signals = &file["quota"]["signals"];
    let prefix = format!("Anthropic-Ratelimit-Unified-{period}");
    let reset = signals[format!("{prefix}-Reset")].as_str()?.parse().ok()?;
    let used = if signals[format!("{prefix}-Status")] == "rejected" {
        100.0
    } else {
        signals[format!("{prefix}-Utilization")]
            .as_str()?
            .parse::<f64>()
            .ok()?
            * 100.0
    };
    (reset > now).then_some(Window { used, reset })
}

fn exhausted_reset(window: Option<Window>, now: i64) -> Option<i64> {
    let w = window?;
    (w.used >= 100.0 && w.reset > now && w.reset <= now + 5 * 3600 + 60).then_some(w.reset)
}

// Only the linked Max subscription has a five-hour stop rule. A running
// but unexhausted window is not evidence that it caused the failure.
pub fn claude_reset() -> Result<()> {
    let (gateway, files) = credentials(&home()?.join(".cliproxy-rs"))?;
    let file = files
        .iter()
        .find(|f| {
            f["name"] == "claude-native.json" && f["provider"] == "claude" && f["disabled"] != true
        })
        .context("no linked Claude account")?;
    let now = Utc::now().timestamp();
    let reset = if let Some(at) = exhausted_reset(quota_signal(file, "5h", now), now) {
        at
    } else {
        eprintln!(
            "CLIProxy has no confirmed five-hour rejection; checking the linked Claude quota"
        );
        exhausted_reset(gateway.claude_usage(file)?.session, now)
            .context("no exhausted five-hour window on the linked Claude account")?
    };
    println!("{reset}");
    Ok(())
}

// CLIProxy derives auth_index from the credential path. Relinking that
// path must not carry the old account's plan or consumption into the new one.
fn history_key(file: &Value) -> Option<String> {
    let index = auth_index(file).ok()?;
    let identity = if file["provider"] == "claude" {
        &file["email"]
    } else {
        &file["id_token"]["chatgpt_account_id"]
    };
    let id = identity.as_str().filter(|s| !s.is_empty())?;
    Some(format!("{index}:{:x}", Sha256::digest(id)))
}

pub fn route_claude(requested: Option<Routing>, sync: Option<bool>, export: bool) -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    if export {
        println!("{}", json!(Preference::read(&dir)?.shared()));
        return Ok(());
    }
    let _lock = super::lock_claude(&dir)?;
    let path = dir.join("claude-routing.json");
    let old = Preference::read(&dir)?;
    let mut pref = old.clone();
    pref.update(requested, sync)?;
    let mode = pref.choice.mode;
    let (gateway, files) = credentials(&dir)?;
    let active = files
        .iter()
        .filter(|f| f["provider"] == "claude" && f["disabled"] != true);
    let Some(max) = active.clone().find(|f| f["name"] == "claude-native.json") else {
        ensure!(
            requested.is_none() && sync.is_none(),
            "no active linked Claude account"
        );
        return Ok(());
    };
    let mut others = active.filter(|f| f["name"] != max["name"]);
    let Some(other) = others.next() else {
        ensure!(
            requested.is_none() && sync.is_none(),
            "no active second Claude account"
        );
        return Ok(());
    };
    ensure!(
        others.next().is_none(),
        "Claude priority policy expects two active subscriptions"
    );
    ensure!(
        other["priority"].as_i64().unwrap_or(0) == 0,
        "expected default priority on second Claude subscription"
    );

    // Reuse Pace's identity-checked readings. Without a running desktop, the
    // weekly resets and exhausted windows also come from CLIProxy's headers.
    let now = Utc::now().timestamp();
    let snapshot: Value = util::load_json(&dir.join("pace-report.json"))?;
    let limits = |file: &Value| -> Result<Limits> {
        let mut limits = cached_limits(&snapshot, file, now).unwrap_or_default();
        if let Some(week) = quota_signal(file, "7d", now)
            && (limits.weekly.is_none() || week.used >= 100.0)
        {
            limits.weekly = Some(week);
        }
        if limits.weekly.is_none() {
            eprintln!(
                "CLIProxy: no current weekly reset in Pace or response headers; checking Claude usage"
            );
            limits = gateway.claude_usage(file)?;
        }
        if let Some(session) = quota_signal(file, "5h", now).filter(|s| s.used >= 100.0) {
            limits.session = Some(session);
        }
        Ok(limits)
    };
    let priority = match mode {
        Routing::SoonestReset => 0,
        _ => max_priority(mode, &limits(max)?, &limits(other)?, now)?,
    };
    if max["priority"].as_i64().unwrap_or(0) != priority {
        gateway
            .agent
            .patch(format!("{URL}/v8/management/credentials/fields"))
            .header("Authorization", &gateway.bearer)
            .send_json(json!({"name":max["name"], "priority":priority}))?;
        eprintln!("CLIProxy: changed Claude Max priority to {priority}");
    }
    if pref != old {
        util::store_json(&path, &pref)?;
    }
    if requested.is_some() || sync.is_some() {
        println!(
            "{}",
            json!({"routing":mode, "sync":pref.sync, "priority":priority})
        );
    }
    Ok(())
}

fn cached_limits(snapshot: &Value, file: &Value, now: i64) -> Option<Limits> {
    let report = &snapshot["report"];
    if !(0..900).contains(&(now - report["checked"].as_i64()?)) {
        return None;
    }
    let key = history_key(file)?;
    let index = snapshot["keys"]
        .as_array()?
        .iter()
        .position(|k| k == &key)?;
    let row = &report["accounts"][index];
    let limits: Limits = serde_json::from_value(row["limits"].clone()).ok()?;
    limits.current_week(now).ok()?;
    Some(limits)
}

fn print_report(dir: &std::path::Path, mut report: Value, files: &[Value], now: i64) -> Result<()> {
    // A routing change must be visible even when the quota snapshot is cached.
    let pref = Preference::read(dir)?;
    report["routing"] = json!(pref.choice.mode);
    report["sync"] = json!(pref.sync);
    report["cache"] = cache::summary(dir, now).unwrap_or_else(|e| {
        eprintln!("Pace: cache counters unavailable: {e:#}");
        Value::Null
    });
    for (row, file) in report["accounts"]
        .as_array_mut()
        .context("missing accounts")?
        .iter_mut()
        .zip(files)
    {
        if file["provider"] != "claude" {
            continue;
        }
        row["priority"] = json!(file["priority"].as_i64().unwrap_or_default());
        row["cooling"] = json!(file["unavailable"] == true);
        row["native"] = json!(file["name"] == "claude-native.json");
        if row["unavailable"] != true {
            for (period, name) in [("5h", "session"), ("7d", "weekly")] {
                if let Some(w) = quota_signal(file, period, now).filter(|w| w.used >= 100.) {
                    row["limits"][name] = json!(w);
                }
            }
        }
    }
    println!("{report}");
    Ok(())
}

pub fn report(cached: bool) -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    // Both applets start together. Serialize the history update and reuse
    // the first reading, except on an explicit refresh or a window reset.
    let lock = std::fs::File::create(dir.join("pace.lock"))?;
    lock.lock()?;
    let now = Utc::now().timestamp();
    let cache = dir.join("pace-report.json");
    let (gateway, mut files) = credentials(&dir)?;
    files.retain(|f| {
        f["disabled"] != true && (f["provider"] == "claude" || f["provider"] == "codex")
    });
    let keys: Vec<_> = files.iter().map(history_key).collect();
    if cached {
        let snapshot: Value = util::load_json(&cache)?;
        let report = &snapshot["report"];
        if snapshot["keys"] == json!(keys)
            && report["checked"]
                .as_i64()
                .is_some_and(|at| (0..240).contains(&(now - at)))
            && report["accounts"].as_array().is_some_and(|rows| {
                rows.iter().all(|row| {
                    row["limits"]["weekly"]["reset"]
                        .as_i64()
                        .is_some_and(|at| at > now)
                })
            })
        {
            return print_report(&dir, report.clone(), &files, now);
        }
    }
    let path = dir.join("pace-history.json");
    let mut history: BTreeMap<String, History> = util::load_json(&path)?;
    let mut rows = vec![];
    history.retain(|key, _| keys.iter().flatten().any(|k| k == key));
    for (file, key) in files.iter().zip(&keys) {
        let provider = if file["provider"] == "claude" {
            "Claude"
        } else {
            "OpenAI"
        };
        let name = file["note"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(provider);
        let mut row = key
            .as_ref()
            .context("missing subscription identity")
            .and_then(|key| gateway.account(file, history.entry(key.clone()).or_default(), now))
            .unwrap_or_else(|e| {
                eprintln!("Pace: {provider} quota unavailable: {e:#}");
                json!({"unavailable":true})
            });
        row["provider"] = json!(provider);
        row["name"] = json!(name);
        rows.push(row);
    }
    util::store_json(&path, &history)?;
    let report = json!({"checked":now,"accounts":rows});
    util::store_json(&cache, &json!({"keys":keys,"report":report}))?;
    print_report(&dir, report, &files, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_first_except_for_exhaustion_or_an_earlier_reset_in_the_final_day() -> Result<()> {
        let week = |reset| Limits {
            weekly: Some(Window { used: 50.0, reset }),
            ..Limits::default()
        };
        let auto = |a: &Limits, b: &Limits, now| max_priority(Routing::Auto, a, b, now);
        let mut max = week(3 * DAY);
        assert_eq!(auto(&max, &week(DAY + 1), 0)?, 1);
        assert_eq!(auto(&max, &week(DAY), 0)?, -1);
        assert_eq!(auto(&week(600), &week(1200), 0)?, 1);
        assert!(auto(&max, &week(0), 0).is_err());
        assert_eq!(max_priority(Routing::MaxFirst, &max, &week(DAY), 0)?, 1);
        assert_eq!(
            max_priority(Routing::UltraFirst, &max, &week(4 * DAY), 0)?,
            -1
        );
        max.session = Some(Window {
            used: 100.0,
            reset: 1000,
        });
        assert_eq!(auto(&max, &week(4 * DAY), 999)?, -1);
        assert_eq!(auto(&max, &week(4 * DAY), 1000)?, 1);
        max.weekly.as_mut().unwrap().used = 100.0;
        assert_eq!(auto(&max, &week(4 * DAY), 1000)?, -1);
        assert_eq!(auto(&week(4 * DAY), &max, 2 * DAY)?, 1);
        assert_eq!(
            max_priority(Routing::MaxFirst, &max, &week(4 * DAY), 0)?,
            -1
        );
        Ok(())
    }

    #[test]
    fn resume_requires_a_current_exhausted_session() {
        let reset = |status, now| {
            let file = json!({"quota":{"signals":{
                "Anthropic-Ratelimit-Unified-5h-Status":status,
                "Anthropic-Ratelimit-Unified-5h-Reset":"600",
                "Anthropic-Ratelimit-Unified-5h-Utilization":"0.4"
            }}});
            exhausted_reset(quota_signal(&file, "5h", now), now)
        };
        assert_eq!(reset("allowed", 0), None);
        assert_eq!(reset("rejected", 0), Some(600));
        assert_eq!(reset("rejected", 600), None);
        assert_eq!(
            exhausted_reset(
                Some(Window {
                    used: 100.,
                    reset: DAY
                }),
                0
            ),
            None
        );
    }

    #[test]
    fn relinking_invalidates_history_but_renaming_does_not() {
        let mut file = json!({"auth_index":"native","provider":"claude","email":"a@example.org"});
        let original = history_key(&file);
        assert!(original.is_some());
        file["note"] = json!("New label");
        assert_eq!(original, history_key(&file));
        file["email"] = json!("b@example.org");
        assert_ne!(original, history_key(&file));
    }

    #[test]
    fn weekly_windows_are_not_session_windows() -> Result<()> {
        let data = json!({"rate_limit":{"primary_window":{"used_percent":30,"limit_window_seconds":604800,"reset_at":1797847217},"secondary_window":null}});
        let codex = codex_limits(&data)?;
        assert!(codex.session.is_none());
        assert_eq!(codex.weekly.unwrap().used, 30.0);
        let data = json!({"limits":[{"kind":"weekly_all","percent":86,"percent_precise":85.8,"resets_at":"2026-12-19T13:00:00Z"}]});
        assert_eq!(claude_limits(&data)?.weekly.unwrap().used, 85.8);
        assert!(claude_limits(&json!({"limits":[]})).is_err());
        Ok(())
    }

    #[test]
    fn history_never_subtracts_the_previous_week() {
        let mut history = History::default();
        let sample = |used, reset| Window { used, reset };
        assert_eq!(history.observe(0, sample(70., 400)), None);
        history.observe(300, sample(74., 400));
        history.observe(600, sample(1., 605200));
        assert_eq!(history.observe(DAY, sample(6., 605200)), Some((10., DAY)));
        history.samples.remove(2);
        assert_eq!(history.observe(DAY, sample(6., 605200)), None);
    }

    #[test]
    fn rate_warms_up_and_recovers_after_a_meter_correction() {
        let mut h = History::default();
        let week = |used| Window { used, reset: DAY };
        assert_eq!(h.observe(0, week(2.)), None);
        assert_eq!(h.observe(3600, week(4.)), Some((48., 3600)));
        assert_eq!(h.observe(3900, week(3.)), None);
        assert_eq!(h.observe(7500, week(4.)), Some((24., 3600)));
    }
}
