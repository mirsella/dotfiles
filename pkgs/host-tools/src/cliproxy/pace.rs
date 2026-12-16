use super::{
    URL, home, key,
    preference::{self, Packet, Preference, Sync},
    util,
};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub mod api;
mod learning;
use learning::{Feedback, SessionCost, Traffic};

const DAY: i64 = 86400;
const HOUR: i64 = 3600;
const HISTORY: i64 = 28 * DAY;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Samples {
    samples: BTreeMap<String, Vec<(i64, Window)>>,
    #[serde(default)]
    requests: BTreeMap<String, Vec<(i64, u32)>>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct Window {
    used: f64,
    reset: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct History {
    profile: Option<(i64, String)>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activity: Option<Activity>,
    #[serde(default)]
    feedback: Feedback,
    #[serde(default)]
    traffic: Traffic,
    #[serde(default)]
    session_cost: SessionCost,
    samples: Vec<(i64, Window)>,
}

// T3 knows when runs started but not their weekly cost or which Claude
// subscription served them. Use it only to shape the hourly prior.
#[derive(Serialize, Deserialize)]
struct Activity {
    imported: i64,
    starts: [u32; 24],
}

#[derive(Serialize, Deserialize)]
struct Pattern {
    daily: f64,
    #[serde(rename = "sampleSeconds")]
    seconds: i64,
    hourly: [f64; 24],
    #[serde(default)]
    weekend: Option<[f64; 24]>,
}

fn slot(at: i64) -> (usize, usize) {
    let local = DateTime::from_timestamp(at, 0)
        .unwrap()
        .with_timezone(&Local);
    (
        usize::from(local.weekday().number_from_monday() >= 6),
        local.hour() as usize,
    )
}

impl Pattern {
    fn demand(&self, mut start: i64, end: i64) -> f64 {
        let mut total = 0.;
        while start < end {
            let until = end.min(start - start.rem_euclid(HOUR) + HOUR);
            let (kind, h) = slot(start);
            let rates = if kind == 1 {
                self.weekend.as_ref().unwrap_or(&self.hourly)
            } else {
                &self.hourly
            };
            total += rates[h] * (until - start) as f64 / HOUR as f64;
            start = until;
        }
        total
    }
}

impl History {
    fn prior(&self, now: i64) -> [f64; 24] {
        let uniform = 1. / 24.;
        let Some(activity) = &self.activity else {
            return [uniform; 24];
        };
        let total: f64 = activity.starts.iter().map(|&n| f64::from(n)).sum();
        if total == 0. {
            return [uniform; 24];
        }
        // Leave room for other users on Claude. Fade the seed as actual
        // account history takes over, including on machines that sleep.
        let weight = if self.profile.is_some() { 0.5 } else { 0.8 }
            * (1. - (now - activity.imported) as f64 / HISTORY as f64);
        activity
            .starts
            .map(|n| uniform + weight * (f64::from(n) / total - uniform))
    }

    fn observe(&mut self, now: i64, current: Window) -> Option<Pattern> {
        let mut rate = self.estimate(now, current)?;
        self.feedback.adjust(now, current, &mut rate);
        Some(rate)
    }

    fn estimate(&mut self, now: i64, current: Window) -> Option<Pattern> {
        self.activity = self
            .activity
            .take()
            .filter(|a| (now - HISTORY..=now).contains(&a.imported));
        let prior = self.prior(now);
        // Keep fine-grained recent readings and one per hour further back.
        let mut bucket = None;
        self.samples.retain(|(at, _)| {
            if !(now - HISTORY..now).contains(at) {
                return false;
            }
            *at >= now - 7 * DAY || bucket.replace(at / HOUR) != Some(at / HOUR)
        });
        if self.samples.last().is_none_or(|(at, _)| now - at >= 120) {
            self.samples.push((now, current));
        }
        let elapsed = now - self.samples.first()?.0;
        let days = elapsed / DAY;
        // A partial workday misses quieter hours. The weekly meter covers
        // the time before installation too, including other people's use.
        let cycle = now + 7 * DAY - current.reset;
        let baseline = || {
            (cycle >= HOUR && elapsed >= HOUR).then(|| {
                let daily = current.used * DAY as f64 / cycle as f64;
                Pattern {
                    daily,
                    seconds: cycle,
                    hourly: prior.map(|share| share * daily),
                    weekend: None,
                }
            })
        };
        if days == 0 {
            return baseline();
        }
        let start = now - days * DAY;
        let mut usage = [0.; 24];
        let mut exposure = [0.; 24];
        let mut by_kind = [[0.; 24]; 2];
        let mut hours = [[0.; 24]; 2];
        let mut seconds = 0;
        let mut prev = self.samples[0];
        for &(end, next) in self
            .samples
            .iter()
            .skip(1)
            .chain(std::iter::once(&(now, current)))
        {
            let (a, w) = prev;
            prev = (end, next);
            if end <= start || end <= a {
                continue;
            }
            let (from, consumed) =
                if (next.reset - w.reset).abs() <= 60 && next.used >= w.used && w.used < 100. {
                    (a, next.used - w.used)
                } else if a < w.reset && end > w.reset && end - a <= 900 {
                    (w.reset, next.used)
                } else {
                    // A correction, capped meter or missed reset isn't idle time.
                    continue;
                };
            let weight = 0.5_f64.powf(((now - end) / DAY) as f64 / 3.);
            let mut t = from.max(start);
            seconds += end - t;
            while t < end {
                let until = end.min(t - t.rem_euclid(HOUR) + HOUR);
                let (kind, h) = slot(t);
                let span = weight * (until - t) as f64;
                let amount = consumed * span / (end - from) as f64;
                exposure[h] += span / HOUR as f64;
                usage[h] += amount;
                hours[kind][h] += span / HOUR as f64;
                by_kind[kind][h] += amount;
                t = until;
            }
        }
        if seconds < DAY - 900 {
            return baseline();
        }
        let daily = usage.iter().sum::<f64>() * 24. / exposure.iter().sum::<f64>();
        // Two days of prior weight until the measured pattern repeats.
        let mut hourly: [f64; 24] =
            std::array::from_fn(|h| (usage[h] + 2. * daily * prior[h]) / (exposure[h] + 2.));
        if daily > 0. {
            let scale = daily / hourly.iter().sum::<f64>();
            for h in &mut hourly {
                *h *= scale;
            }
        }
        // Shrink each day type toward the all-days pattern. A lone weekday
        // or weekend must not make the other five/two days look idle.
        let split = hours.iter().all(|h| h.iter().sum::<f64>() >= 6.);
        let rates = |kind: usize| {
            std::array::from_fn(|h| (by_kind[kind][h] + 2. * hourly[h]) / (hours[kind][h] + 2.))
        };
        Some(Pattern {
            daily,
            seconds,
            hourly: if split { rates(0) } else { hourly },
            weekend: split.then(|| rates(1)),
        })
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

    fn available(&self, now: i64) -> Result<Option<Window>> {
        let week = self.current_week(now)?;
        let blocked = self
            .session
            .is_some_and(|s| s.used >= 100. && s.reset > now);
        Ok((week.used < 100. && !blocked).then_some(week))
    }

    fn max_running_fast(&self, now: i64) -> bool {
        self.session.is_some_and(|s| {
            let remaining = s.reset - now;
            // Five points of slack (15 minutes) absorb short initial bursts.
            (1..=5 * HOUR + 60).contains(&remaining)
                && s.used > 100. * (1. - remaining.min(5 * HOUR) as f64 / (5 * HOUR) as f64) + 5.
        })
    }

    fn merge_session(&mut self, file: &Value, now: i64) {
        if let Some(s) = quota_signal(file, "5h", now)
            && s.reset <= now + 5 * HOUR + 60
            && (0.0..=100.0).contains(&s.used)
            && self.session.is_none_or(|old| {
                old.reset <= now
                    || s.used >= 100.
                    || ((s.reset - old.reset).abs() <= 60 && s.used > old.used)
            })
        {
            self.session = Some(s);
        }
    }
}

// A cutover needs both Claude roles (including the linked Max used
// by the stop rule) and Codex. A depleted but current meter is still valid.
pub(super) fn check_remote_accounts(report: &Value, now: i64) -> Result<()> {
    let rows = report["accounts"]
        .as_array()
        .context("missing Pace accounts")?;
    ensure!(
        rows.iter().filter(|r| r["provider"] == "Claude").count() == 2,
        "Claude priority policy expects two active subscriptions"
    );
    for (provider, plan, native) in [
        ("Claude", Some("Max"), true),
        ("Claude", Some("Ultra"), false),
        ("OpenAI", None, false),
    ] {
        let label = plan.unwrap_or(provider);
        let row = rows
            .iter()
            .find(|r| {
                r["provider"] == provider
                    && plan.is_none_or(|p| r["plan"] == p && r["native"] == native)
                    && r["unavailable"] != true
            })
            .with_context(|| format!("missing {label} quota on Predator"))?;
        if plan == Some("Ultra") {
            ensure!(
                row["priority"] == 0,
                "expected default Ultra priority on Predator"
            );
        }
        Limits::deserialize(&row["limits"])?
            .current_week(now)
            .with_context(|| format!("invalid {label} quota on Predator"))?;
    }
    Ok(())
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
fn max_priority(
    mode: Routing,
    max: &Limits,
    other: &Limits,
    now: i64,
    pattern: Option<&Pattern>,
) -> Result<i64> {
    Ok(match (max.available(now)?, other.available(now)?) {
        (None, None) => 0,
        (None, Some(_)) => -1,
        (Some(_), Some(ultra)) if mode == Routing::Auto => {
            // Max is personal. Only spend shared headroom to relieve a fast
            // five-hour window or to avoid wasting Ultra's last day.
            let until = ultra.reset - HOUR;
            let even = 100. * (until - now).max(0) as f64 / (7 * DAY - HOUR) as f64;
            let reserve = pattern.map_or(even, |p| even.max(p.demand(now, until)));
            let surplus = 100. - ultra.used > reserve + 2.;
            if now >= until || (surplus && (ultra.reset <= now + DAY || max.max_running_fast(now)))
            {
                -1
            } else {
                1
            }
        }
        (Some(_), Some(_)) if mode == Routing::UltraFirst => -1,
        _ => 1,
    })
}

// A change of priority alone never moves a bound session. Issue a short
// permit only with a fresh forecast and both plans available. Request bytes
// are a cost proxy, not a conversion from tokens to subscription points.
fn transfer_permit(
    now: i64,
    checked: i64,
    max: &Limits,
    other: &Limits,
    target: &str,
    pattern: &Pattern,
) -> Result<Option<Value>> {
    let (Some(_), Some(ultra)) = (max.available(now)?, other.available(now)?) else {
        return Ok(None);
    };
    if !(0..360).contains(&(now - checked)) || ultra.reset > now + HOUR {
        return Ok(None);
    }
    let unused = 100. - ultra.used - pattern.demand(now, ultra.reset);
    if unused < 1. {
        return Ok(None);
    }
    let max_bytes = if unused >= 3. {
        1024 * 1024
    } else {
        256 * 1024
    };
    Ok(Some(json!({"target":target, "reset":ultra.reset,
        "expires":ultra.reset.min(now + 90).min(checked + 360), "max_bytes":max_bytes})))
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
    is_server: bool,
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
        if history.plan.as_deref().is_some_and(|old| old != plan) {
            eprintln!("Pace: plan changed; starting a new history for {plan}");
            *history = History {
                profile: history.profile.take(),
                ..History::default()
            };
        }
        history.plan = Some(plan.to_owned());
        let week = limits.current_week(now)?;
        let rate = history.observe(now, week);
        history.traffic.record(now, file);
        let session_cost = history.session_cost.observe(now, week, limits.session);
        let split = history
            .traffic
            .split(&history.samples, week, self.is_server);
        let mut trace = BTreeMap::new();
        for &(at, w) in &history.samples {
            if (w.reset - week.reset).abs() <= 60 {
                trace.insert(at / HOUR, (at, 100. - w.used));
            }
        }
        Ok(
            json!({"plan":plan,"price":price,"limits":limits,"split":split,
            "recentRequests":history.traffic.recent(now), "sessionCost":session_cost,
            "checks":history.feedback.checks, "error6h":history.feedback.error,
            "weekend":rate.as_ref().and_then(|p|p.weekend),
            "observedActive":history.samples.iter().any(|(t,w)| *t>=now-DAY && w.used<100.),
            "daily":rate.as_ref().map(|p|p.daily), "sampleSeconds":rate.as_ref().map(|p|p.seconds),
            "hourly":rate.map(|p|p.hourly),"trace":trace.into_values().collect::<Vec<_>>()}),
        )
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
        is_server: keys
            .lines()
            .any(|line| line.starts_with("CLIPROXY_LAPTOP_KEY=")),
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
    let dir = home()?.join(".cliproxy-rs");
    let reset = match api::Client::configured(&dir)? {
        Some(client) => client.claude_reset()?,
        None => linked_reset(&dir)?,
    }
    .context("no exhausted five-hour window on the linked Claude account")?;
    println!("{reset}");
    Ok(())
}

fn linked_reset(dir: &std::path::Path) -> Result<Option<i64>> {
    let (gateway, files) = credentials(dir)?;
    let file = files
        .iter()
        .find(|f| {
            f["name"] == "claude-native.json" && f["provider"] == "claude" && f["disabled"] != true
        })
        .context("no linked Claude account")?;
    let now = Utc::now().timestamp();
    if let Some(at) = exhausted_reset(quota_signal(file, "5h", now), now) {
        return Ok(Some(at));
    }
    eprintln!("CLIProxy has no confirmed five-hour rejection; checking the linked Claude quota");
    Ok(exhausted_reset(gateway.claude_usage(file)?.session, now))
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

// Fill holes from when a workstation slept. Never add two devices' readings:
// both see the same account-wide meter. Only request counts are device-local.
fn exchange_samples(
    dir: &std::path::Path,
    incoming: Samples,
    mut outgoing: Option<&mut Samples>,
) -> Result<()> {
    let lock = std::fs::File::create(dir.join("pace.lock"))?;
    lock.lock()?;
    let path = dir.join("pace-history.json");
    let mut history: BTreeMap<String, History> = util::load_json(&path)?;
    let mut changed = false;
    let now = Utc::now().timestamp();
    for (key, h) in &mut history {
        let Some((_, hash)) = key.split_once(':') else {
            continue;
        };
        let Some(plan) = &h.plan else { continue };
        let id = format!("{hash}:{plan}");
        let mut hours = BTreeMap::new();
        for &(t, w) in &h.samples {
            if t >= now - HISTORY {
                hours.insert(t / HOUR, (t, w));
            }
        }
        if let Some(out) = outgoing.as_deref_mut() {
            out.samples
                .insert(id.clone(), hours.values().copied().collect());
            out.requests.insert(
                id.clone(),
                h.traffic.local.iter().map(|(&at, &n)| (at, n)).collect(),
            );
        }
        if let Some(counts) = incoming.requests.get(&id) {
            changed |= h.traffic.receive(now, counts);
        }
        if let Some(samples) = incoming.samples.get(&id) {
            let before = h.samples.len();
            for &(t, w) in samples {
                if (now - HISTORY..=now).contains(&t)
                    && (0.0..=100.0).contains(&w.used)
                    && w.reset > t
                    && w.reset <= t + 7 * DAY + 60
                    && hours.insert(t / HOUR, (t, w)).is_none()
                {
                    h.samples.push((t, w));
                }
            }
            if h.samples.len() != before {
                h.samples.sort_by_key(|s| s.0);
                changed = true;
            }
        }
    }
    if changed {
        util::store_json(&path, &history)?;
    }
    Ok(())
}

fn outgoing_packet(dir: &std::path::Path, pref: &Preference, incoming: Samples) -> Result<Packet> {
    let choice = pref.shared().cloned();
    let mut samples = Samples::default();
    if choice.is_some() {
        exchange_samples(dir, incoming, Some(&mut samples))?;
    }
    Ok(Packet { choice, samples })
}

pub fn route_claude(
    requested: Option<Routing>,
    sync: Option<bool>,
    export: bool,
    receive: bool,
) -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    if let Some(client) = api::Client::configured(&dir)? {
        ensure!(
            !receive && !export && sync.is_none(),
            "peer sync is disabled for centralized Pace"
        );
        // Predator's timer reconciles priority. A local timer must never
        // forward an old desktop choice or initiate a peer exchange.
        if let Some(mode) = requested {
            println!("{}", client.set_mode(mode)?);
        }
        return Ok(());
    }
    if export {
        println!("{}", json!(Preference::read(&dir)?.shared()));
        return Ok(());
    }
    let packet = receive
        .then(|| Packet::read(std::io::stdin().lock()))
        .transpose()?;
    let mut lock = super::lock_claude(&dir)?;
    let path = dir.join("claude-routing.json");
    let old = Preference::read(&dir)?;
    let mut pref = old.clone();
    if let Some(peer) = packet {
        ensure!(peer.choice.is_some(), "missing peer choice");
        pref.accept(peer.choice);
        if pref != old {
            util::store_json(&path, &pref)?;
        }
        // The local minute timer applies the saved choice. Never make the SSH
        // reply wait for a quota request on the receiving machine.
        drop(lock);
        println!("{}", json!(outgoing_packet(&dir, &pref, peer.samples)?));
        return Ok(());
    }
    let interactive = requested.is_some() || sync.is_some();
    let push = pref.update(requested, sync)?;
    if pref != old {
        util::store_json(&path, &pref)?;
    }
    // Neither end holds its local lock over SSH. A simultaneous later edit
    // supersedes this acknowledgement, and incoming changes never echo.
    if push || (!interactive && pref.periodic_sync(&crate::monitoring::hostname()?)) {
        drop(lock);
        let reply = preference::send(outgoing_packet(&dir, &pref, Samples::default())?);
        lock = super::lock_claude(&dir)?;
        let current = Preference::read(&dir)?;
        if current.choice != pref.choice || current.sync == Sync::Off {
            pref = current;
        } else {
            match reply {
                Ok(peer) => {
                    pref.accept(peer.choice);
                    if pref.sync == Sync::Connected {
                        exchange_samples(&dir, peer.samples, None)?;
                    }
                }
                Err(error) => {
                    eprintln!("Pace: keeping local routing; peer sync failed: {error:#}");
                    pref.sync = Sync::Offline;
                }
            }
            if pref != current {
                util::store_json(&path, &pref)?;
            }
        }
    }
    // A Claude API outage must not block sharing the other accounts' data.
    let priority = apply_priority(&dir, pref.choice.mode, interactive)?;
    drop(lock);
    if interactive {
        println!(
            "{}",
            json!({"routing":pref.choice.mode,"sync":pref.sync,"priority":priority})
        );
    }
    Ok(())
}

fn apply_priority(dir: &std::path::Path, mode: Routing, interactive: bool) -> Result<i64> {
    let (gateway, files) = credentials(dir)?;
    let active = files
        .iter()
        .filter(|f| f["provider"] == "claude" && f["disabled"] != true);
    let Some(max) = active.clone().find(|f| f["name"] == "claude-native.json") else {
        ensure!(!interactive, "no active linked Claude account");
        return Ok(0);
    };
    let mut others = active.filter(|f| f["name"] != max["name"]);
    let Some(other) = others.next() else {
        ensure!(!interactive, "no active second Claude account");
        return Ok(0);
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
            && limits
                .weekly
                .is_none_or(|old| (week.reset - old.reset).abs() <= 60 && week.used > old.used)
        {
            limits.weekly = Some(week);
        }
        if limits.weekly.is_none() {
            eprintln!(
                "CLIProxy: no current weekly reset in Pace or response headers; checking Claude usage"
            );
            limits = gateway.claude_usage(file)?;
        }
        limits.merge_session(file, now);
        Ok(limits)
    };
    let mut permit = None;
    let priority = match mode {
        Routing::SoonestReset => 0,
        _ => {
            let row = cached_row(&snapshot, other, now);
            let pattern = row
                .filter(|row| row["hourly"].is_array())
                .map(|row| serde_json::from_value::<Pattern>(row.clone()))
                .transpose()?;
            let personal = limits(max)?;
            let shared = limits(other)?;
            let priority = max_priority(mode, &personal, &shared, now, pattern.as_ref())?;
            if mode == Routing::Auto
                && priority == -1
                && max["unavailable"] != true
                && other["unavailable"] != true
                && cached_row(&snapshot, max, now).is_some_and(|r| r["plan"] == "Max")
                && row.is_some_and(|r| r["plan"] == "Ultra")
                && let Some(pattern) = &pattern
            {
                permit = transfer_permit(
                    now,
                    snapshot["report"]["checked"]
                        .as_i64()
                        .context("missing meter timestamp")?,
                    &personal,
                    &shared,
                    other["id"]
                        .as_str()
                        .context("missing Ultra credential ID")?,
                    pattern,
                )?;
            }
            priority
        }
    };
    // The management listing omits custom metadata. Explicitly revoke a
    // previous permit even if a manual mode keeps the same priority.
    let mirror: Value = util::load_json(&dir.join("auth/claude-native.json"))?;
    let permit = permit.unwrap_or(Value::Null);
    if max["priority"].as_i64().unwrap_or(0) != priority || mirror["pace_transfer"] != permit {
        gateway
            .agent
            .patch(format!("{URL}/v8/management/credentials/fields"))
            .header("Authorization", &gateway.bearer)
            .send_json(json!({"name":max["name"], "priority":priority, "pace_transfer":permit}))?;
        eprintln!(
            "CLIProxy: Max priority {priority}, final-hour transfer permitted: {}",
            !permit.is_null()
        );
    }
    Ok(priority)
}

fn cached_row<'a>(snapshot: &'a Value, file: &Value, now: i64) -> Option<&'a Value> {
    let report = &snapshot["report"];
    if !(0..900).contains(&(now - report["checked"].as_i64()?)) {
        return None;
    }
    let key = history_key(file)?;
    let index = snapshot["keys"]
        .as_array()?
        .iter()
        .position(|k| k == &key)?;
    Some(&report["accounts"][index])
}

fn cached_limits(snapshot: &Value, file: &Value, now: i64) -> Option<Limits> {
    let row = cached_row(snapshot, file, now)?;
    let limits = Limits::deserialize(&row["limits"]).ok()?;
    limits.current_week(now).ok()?;
    Some(limits)
}

fn live_report(
    dir: &std::path::Path,
    mut report: Value,
    files: &[Value],
    now: i64,
) -> Result<Value> {
    // A routing change must be visible even when the quota snapshot is cached.
    let pref = Preference::read(dir)?;
    report["routing"] = json!(pref.choice.mode);
    report["sync"] = json!(pref.sync);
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
            let mut limits = Limits::deserialize(&row["limits"])?;
            limits.merge_session(file, now);
            row["limits"]["session"] = json!(limits.session);
            if let Some(w) = quota_signal(file, "7d", now).filter(|w| w.used >= 100.) {
                row["limits"]["weekly"] = json!(w);
            }
        }
    }
    Ok(report)
}

pub fn report(cached: bool) -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let report = match api::Client::configured(&dir)? {
        Some(client) => client.report()?,
        None => local_report(&dir, cached)?,
    };
    println!("{report}");
    Ok(())
}

fn subscriptions(dir: &std::path::Path) -> Result<(Gateway, Vec<Value>)> {
    let (gateway, mut files) = credentials(dir)?;
    files.retain(|f| {
        f["disabled"] != true && (f["provider"] == "claude" || f["provider"] == "codex")
    });
    Ok((gateway, files))
}

// Never reuse readings from before a credential was relinked. The collector
// refreshes sooner than the API's deadline so clients can read during a poll.
fn cached_report(
    mut snapshot: Value,
    keys: &[Option<String>],
    now: i64,
    ttl: i64,
) -> Option<Value> {
    let report = snapshot["report"].take();
    let age = now - report["checked"].as_i64()?;
    (keys.iter().all(Option::is_some)
        && snapshot["keys"] == json!(keys)
        && report["accounts"].as_array()?.len() == keys.len()
        && (0..ttl).contains(&age))
    .then_some(report)
}

fn local_report(dir: &std::path::Path, cached: bool) -> Result<Value> {
    // Both applets start together. Serialize the history update and reuse
    // the first reading, except on an explicit refresh or a window reset.
    let lock = std::fs::File::create(dir.join("pace.lock"))?;
    lock.lock()?;
    let now = Utc::now().timestamp();
    let cache = dir.join("pace-report.json");
    let (gateway, files) = subscriptions(dir)?;
    let keys: Vec<_> = files.iter().map(history_key).collect();
    if cached
        && let Some(report) = cached_report(util::load_json(&cache)?, &keys, now, 240)
        && report["accounts"].as_array().is_some_and(|rows| {
            rows.iter().all(|row| {
                row["limits"]["weekly"]["reset"]
                    .as_i64()
                    .is_some_and(|at| at > now)
            })
        })
    {
        return live_report(dir, report, &files, now);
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
    live_report(dir, report, &files, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutover_requires_current_meters_for_both_roles_and_codex() {
        let limits = json!({"weekly":{"used":100.0,"reset":200},"scoped":{}});
        let mut report = json!({"accounts":[
            {"provider":"Claude","plan":"Max","native":true,"limits":limits},
            {"provider":"Claude","plan":"Ultra","native":false,"priority":0,"limits":limits},
            {"provider":"OpenAI","limits":limits}
        ]});
        assert!(check_remote_accounts(&report, 100).is_ok());
        assert!(check_remote_accounts(&report, 200).is_err());
        report["accounts"][1]["priority"] = json!(1);
        assert!(check_remote_accounts(&report, 100).is_err());
        report["accounts"][1]["priority"] = json!(0);
        let mut extra = report.clone();
        extra["accounts"]
            .as_array_mut()
            .unwrap()
            .push(report["accounts"][1].clone());
        assert!(check_remote_accounts(&extra, 100).is_err());
        report["accounts"][0]["native"] = json!(false);
        assert!(check_remote_accounts(&report, 100).is_err());
        report["accounts"][0]["native"] = json!(true);
        report["accounts"][1]["unavailable"] = json!(true);
        assert!(check_remote_accounts(&report, 100).is_err());
    }

    #[test]
    fn peer_packet_round_trips_activity_and_accepts_older_meters() -> Result<()> {
        let mut packet =
            Packet::read(br#"{"choice":null,"samples":{"user:Ultra":[]}}"#.as_slice())?;
        packet
            .samples
            .requests
            .insert("user:Ultra".into(), vec![(600, 12)]);
        let data = serde_json::to_vec(&packet)?;
        assert_eq!(
            Packet::read(data.as_slice())?.samples.requests["user:Ultra"],
            vec![(600, 12)]
        );
        Ok(())
    }

    #[test]
    fn auto_protects_shared_usage_until_the_final_hour() -> Result<()> {
        let week = |reset| Limits {
            weekly: Some(Window { used: 50.0, reset }),
            ..Limits::default()
        };
        let auto = |a: &Limits, b: &Limits, now| max_priority(Routing::Auto, a, b, now, None);
        let mut max = week(3 * DAY);
        assert_eq!(auto(&max, &week(4 * DAY), 0)?, 1);
        assert_eq!(auto(&max, &week(DAY), 0)?, -1);
        let busy = Pattern {
            daily: 60.,
            seconds: DAY,
            hourly: [2.5; 24],
            weekend: None,
        };
        assert_eq!(
            max_priority(Routing::Auto, &max, &week(DAY), 0, Some(&busy))?,
            1
        );
        let low = Limits {
            weekly: Some(Window {
                used: 99.9,
                reset: HOUR + 1,
            }),
            ..Default::default()
        };
        assert_eq!(auto(&max, &low, 0)?, 1);
        assert_eq!(auto(&max, &low, 1)?, -1);
        assert!(auto(&max, &week(0), 0).is_err());
        assert_eq!(
            max_priority(Routing::MaxFirst, &max, &week(DAY), 0, None)?,
            1
        );
        assert_eq!(
            max_priority(Routing::UltraFirst, &max, &week(4 * DAY), 0, None)?,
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
            max_priority(Routing::MaxFirst, &max, &week(4 * DAY), 0, None)?,
            -1
        );
        Ok(())
    }

    #[test]
    fn max_five_hour_pace_only_borrows_ultra_surplus() -> Result<()> {
        let week = |used| Limits {
            weekly: Some(Window {
                used,
                reset: 3 * DAY,
            }),
            ..Default::default()
        };
        let mut max = week(40.);
        let auto = |m: &Limits, u: &Limits, t| max_priority(Routing::Auto, m, u, t, None);
        let ultra = week(10.);
        assert_eq!(auto(&max, &ultra, 0)?, 1);
        max.session = Some(Window {
            used: 40.,
            reset: 3 * HOUR,
        });
        assert_eq!(auto(&max, &ultra, 0)?, 1);
        let file = json!({"quota":{"signals":{
            "Anthropic-Ratelimit-Unified-5h-Reset":(3 * HOUR).to_string(),
            "Anthropic-Ratelimit-Unified-5h-Utilization":"0.60"
        }}});
        max.merge_session(&file, 0);
        assert_eq!(auto(&max, &ultra, 0)?, -1);
        assert_eq!(auto(&max, &week(80.), 0)?, 1);
        assert_eq!(auto(&max, &ultra, HOUR)?, 1);
        assert_eq!(auto(&max, &ultra, 3 * HOUR)?, 1);
        assert_eq!(max_priority(Routing::MaxFirst, &max, &ultra, 0, None)?, 1);
        Ok(())
    }

    #[test]
    fn final_hour_transfer_needs_fresh_unused_capacity() -> Result<()> {
        let rate = Pattern {
            daily: 48.,
            seconds: DAY,
            hourly: [2.; 24],
            weekend: None,
        };
        let mut max = Limits {
            weekly: Some(Window {
                used: 20.,
                reset: DAY,
            }),
            ..Default::default()
        };
        let permit = |max: &Limits, checked, used, reset| {
            let ultra = Limits {
                weekly: Some(Window { used, reset }),
                ..Default::default()
            };
            transfer_permit(0, checked, max, &ultra, "shared", &rate)
        };
        assert!(permit(&max, 0, 0., HOUR + 1)?.is_none());
        assert!(permit(&max, -360, 0., HOUR)?.is_none());
        assert!(permit(&max, 0, 97.1, HOUR)?.is_none());
        let small = permit(&max, 0, 97., HOUR)?.unwrap();
        assert_eq!(small["max_bytes"], 256 * 1024);
        assert_eq!(small["expires"], 90);
        let big = permit(&max, 0, 90., 30)?.unwrap();
        assert_eq!(big["max_bytes"], 1024 * 1024);
        assert_eq!(big["expires"], 30);
        max.session = Some(Window {
            used: 100.,
            reset: HOUR,
        });
        assert!(permit(&max, 0, 0., HOUR)?.is_none());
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
        assert!(history.observe(0, sample(70., 400)).is_none());
        history.observe(300, sample(74., 400));
        history.observe(600, sample(1., 605200));
        let rate = history.observe(DAY, sample(6., 605200)).unwrap();
        assert!((rate.daily - 10.).abs() < 0.02);
        history.samples.remove(2);
        assert!((history.observe(DAY, sample(6., 605200)).unwrap().daily - 6.).abs() < 0.1);
    }

    #[test]
    fn partial_day_uses_the_cycle_including_previous_idle_hours() {
        let mut h = History::default();
        let week = |used| Window {
            used,
            reset: 7 * DAY,
        };
        assert!(h.observe(12 * HOUR, week(13.)).is_none());
        let rate = h.observe(22 * HOUR, week(28.)).unwrap();
        assert!((rate.daily - 30.55).abs() < 0.01);
    }

    #[test]
    fn activity_only_redistributes_measured_demand() {
        let mut starts = [0; 24];
        starts[14] = 100;
        let sample = |used, reset| Window { used, reset };
        let mut h = History {
            activity: Some(Activity {
                imported: 0,
                starts,
            }),
            ..History::default()
        };
        h.observe(0, sample(0., 7 * DAY));
        let p = h.observe(12 * HOUR, sample(10., 7 * DAY)).unwrap();
        assert!(p.hourly[14] > p.hourly[3]);
        assert!((p.hourly.iter().sum::<f64>() - 20.).abs() < 1e-8);
        assert_eq!(p.daily, 20.);
        h.observe(HISTORY, sample(0., HISTORY + 7 * DAY));
        assert_eq!(h.prior(HISTORY), [1. / 24.; 24]);
        h.observe(HISTORY + 1, sample(0., HISTORY + 7 * DAY));
        assert!(h.activity.is_none());
    }

    #[test]
    fn full_days_learn_busy_hours() {
        let mut h = History::default();
        let mut used = 0.;
        let week = |used| Window {
            used,
            reset: 7 * DAY,
        };
        for i in 0..=72 {
            if (9..=16).contains(&(i % 24)) {
                used += 1.;
            }
            h.estimate(i * HOUR, week(used));
        }
        let p = h.estimate(72 * HOUR, week(used)).unwrap();
        assert!((p.daily - 8.).abs() < 0.01);
        assert!((p.demand(0, DAY) - 8.).abs() < 0.25);
        assert!(p.demand(8 * HOUR, 16 * HOUR) > p.demand(0, 8 * HOUR) * 2.);
    }

    #[test]
    fn learns_quiet_weekends_without_assuming_weekdays_are_quiet() {
        let mut h = History::default();
        let mut used = 0.;
        for i in 0..=168 {
            if i > 0 {
                used += if slot((i - 1) * HOUR).0 == 1 {
                    0.05
                } else {
                    0.5
                };
            }
            h.samples.push((
                i * HOUR,
                Window {
                    used,
                    reset: 8 * DAY,
                },
            ));
        }
        let p = h
            .estimate(
                7 * DAY,
                Window {
                    used,
                    reset: 8 * DAY,
                },
            )
            .unwrap();
        assert!(p.weekend.unwrap().iter().sum::<f64>() < p.hourly.iter().sum::<f64>());
    }
}
