use super::{URL, home, key, util};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub mod api;
pub(super) mod direct;
pub mod grant;
pub mod insights;
mod learning;
mod weekly;
mod workload;
use learning::{Decimal, Feedback, SessionCost, Traffic};
use workload::Workload;

const DAY: i64 = 86400;
const HOUR: i64 = 3600;
const CLAUDE_USAGE: &str = "https://api.anthropic.com/api/oauth/usage";
pub(super) const CODEX_USAGE: &str = "https://chatgpt.com/backend-api/wham/usage";
const BIN: i64 = 600;
// How far from a bin's edge a reading still counts for it.
const BIN_EDGE: i64 = 210;
const HISTORY: i64 = 28 * DAY;
// Provider tier, plan name and relative weekly quota.
const CLAUDE_PLANS: [(&str, &str, u64); 3] = [
    ("default_claude_max_20x", "Ultra", 200),
    ("default_claude_max_5x", "Max", 100),
    ("default_claude_pro", "Pro", 20),
];

// The policy has two roles, set by each account's limits and not its plan name.
// The first has no five-hour limit, or is the larger plan if both are alike.
// Below, "Ultra" means the first role and "Max" the second.
fn comes_first(a: (bool, u64), b: (bool, u64)) -> bool {
    (a.0, std::cmp::Reverse(a.1)) < (b.0, std::cmp::Reverse(b.1))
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
    #[serde(default)]
    windowed: bool, // Has a five-hour limit.
    #[serde(default)]
    decimal: Decimal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activity: Option<Activity>,
    #[serde(default)]
    feedback: Feedback,
    #[serde(default)]
    traffic: Traffic,
    #[serde(default)]
    session_cost: SessionCost,
    #[serde(default)]
    weekly: weekly::Tracker,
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
    #[serde(default)]
    workload: Option<Workload>,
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
        if let Some(load) = &self.workload {
            let (mine, external, _) = load.demand(start, end);
            return mine + external;
        }
        // A flat warmup or replay profile needs no timezone lookups.
        if self.weekend.is_none() && self.hourly.iter().all(|&r| r == self.hourly[0]) {
            return self.hourly[0] * (end - start).max(0) as f64 / HOUR as f64;
        }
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
    // At most one poll away. Never interpolate a missing reset or correction.
    fn pair(&self, start: i64, end: i64) -> Option<(Window, Window)> {
        let nearest = |t: i64| {
            let i = self.samples.partition_point(|(at, _)| *at < t);
            self.samples[i.saturating_sub(1)..]
                .iter()
                .take(2)
                .min_by_key(|(at, _)| (at - t).abs())
                .filter(|(at, _)| (at - t).abs() <= BIN_EDGE)
                .map(|(_, w)| *w)
        };
        let (a, b) = (nearest(start)?, nearest(end)?);
        ((a.reset - b.reset).abs() <= 60 && b.used >= a.used).then_some((a, b))
    }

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
        // Further back, keep only the readings that `pair` can match to request counts.
        self.samples.retain(|(at, _)| {
            (now - HISTORY..now).contains(at)
                && (*at >= now - 7 * DAY || (at + BIN_EDGE) % BIN <= 2 * BIN_EDGE)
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
                    workload: None,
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
        let mut last_hour = None;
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
                let hour = t.div_euclid(HOUR);
                let until = end.min((hour + 1) * HOUR);
                let (kind, h) = match last_hour {
                    Some((previous, s)) if previous == hour => s,
                    _ => {
                        let s = slot(t);
                        last_hour = Some((hour, s));
                        s
                    }
                };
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
            workload: None,
            daily,
            seconds,
            hourly: if split { rates(0) } else { hourly },
            weekend: split.then(|| rates(1)),
        })
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Limits {
    weekly: Option<Window>,
    session: Option<Window>,
    scoped: BTreeMap<String, Window>,
    // Anthropic reports a five-hour limit whose window hasn't started.
    #[serde(default)]
    idle: bool,
    #[serde(default)]
    banked: Vec<Banked>,
}

// A one-off reset the user can still trigger in Claude's settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Banked {
    label: String,
    left: u64,
    ends: i64,
    weekly: bool, // Clears the whole weekly limit, not just one model's.
}

impl Limits {
    // A five-hour limit, whether or not its window has started.
    fn windowed(&self) -> bool {
        self.session.is_some() || self.idle
    }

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

    // Banked resets get used just before they expire, and the week still
    // resets on its own day afterwards.
    fn refill(&self, now: i64) -> Option<i64> {
        let reset = self.weekly?.reset;
        let ends = self.banked.iter().filter(|b| b.weekly).map(|b| b.ends);
        ends.filter(|t| (now + 1..reset).contains(t)).min()
    }

    // For spending decisions only. Meters and history keep the real reset.
    fn planned(&self, now: i64) -> Self {
        let mut limits = self.clone();
        if let (Some(week), Some(refill)) = (&mut limits.weekly, self.refill(now)) {
            week.reset = refill;
        }
        limits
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
            (1..=5 * HOUR + 60).contains(&remaining)
                && s.used > 100. * (1. - remaining.min(5 * HOUR) as f64 / (5 * HOUR) as f64) + 5.
        })
    }

    // Display and routing must see the same fresh signals. Don't let a
    // delayed response undo consumption or revive a previous week's cap.
    // Using a banked reset lowers usage without moving the weekly reset, so
    // headers from well before the reading at `read` can't raise it again.
    fn merge_signals(&mut self, file: &Value, read: i64, now: i64) {
        let stale = file["quota"]["observed_at"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|at| at.timestamp() < read - 300);
        let current = |w: Option<Window>| w.is_some_and(|w| w.reset > now);
        // Headers carry whole percents. Within a point of the precise reading
        // they only repeat it with less detail.
        let ahead =
            |header: f64, read: f64| header > read && (header >= 100. || header >= read + 1.);
        if !(stale && current(self.weekly))
            && let Some(week) = quota_signal(file, "7d", now)
            && week.reset <= now + 7 * DAY + 60
            && (0.0..=100.0).contains(&week.used)
            && self.weekly.is_none_or(|old| {
                old.reset <= now
                    || ((week.reset - old.reset).abs() <= 60 && ahead(week.used, old.used))
            })
        {
            self.weekly = Some(week);
        }
        if !(stale && (self.idle || current(self.session)))
            && let Some(s) = quota_signal(file, "5h", now)
            && s.reset <= now + 5 * HOUR + 60
            && (0.0..=100.0).contains(&s.used)
            && self.session.is_none_or(|old| {
                old.reset <= now
                    || s.used >= 100.
                    || ((s.reset - old.reset).abs() <= 60 && ahead(s.used, old.used))
            })
        {
            self.session = Some(s);
        }
    }
}

// A cutover needs the linked Claude account, whose priority Pace sets, a
// second one and Codex. A depleted but current meter is still valid.
pub(super) fn check_remote_accounts(report: &Value, now: i64) -> Result<()> {
    let rows = report["accounts"]
        .as_array()
        .context("missing Pace accounts")?;
    ensure!(
        rows.iter().filter(|r| r["provider"] == "Claude").count() == 2,
        "Claude priority policy expects two active subscriptions"
    );
    for (label, provider, native) in [
        ("linked Claude", "Claude", true),
        ("second Claude", "Claude", false),
        ("OpenAI", "OpenAI", false),
    ] {
        let row = rows
            .iter()
            .find(|r| {
                r["provider"] == provider
                    && (provider != "Claude" || r["native"] == native)
                    && r["unavailable"] != true
            })
            .with_context(|| format!("missing {label} quota on gateway"))?;
        if provider == "Claude" && !native {
            ensure!(
                row["priority"] == 0,
                "expected default priority on the second Claude subscription"
            );
        }
        Limits::deserialize(&row["limits"])?
            .current_week(now)
            .with_context(|| format!("invalid {label} quota on gateway"))?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Routing {
    #[default]
    PacedReset,
    SoonestReset,
    MaxFirst,
    UltraFirst,
}

// Each weekly spending target follows the provider's actual reset time.
const PACED_LEAD: i64 = 15 * 60;
const PACED_WEEK: i64 = 7 * DAY - PACED_LEAD;
// Ultra points kept for other people's use beyond what Pace learned. Don't size
// it from forecast errors: those come mostly from the owner's own spikes, and
// the owner scales their work to the remaining balance.
const ULTRA_RESERVE: f64 = 4.;

struct Decision {
    choice: i64,
    reason: &'static str,
    move_by: Option<i64>,
}

fn paced_reset(
    now: i64,
    ultra: Window,
    max: Window,
    personal: &Limits,
    p: Option<&Pattern>,
    spans: [i64; 2],
) -> Decision {
    let weeks = [ultra, max];
    let load = p.and_then(|p| p.workload.as_ref());
    let gaps = [0, 1].map(|i| {
        let w = weeks[i];
        let until = w.reset - PACED_LEAD;
        let floor = 100. * (until - now).max(0) as f64 / spans[i] as f64;
        let forecast = load.map_or_else(
            || {
                if i == 0 {
                    p.map_or(0., |p| p.demand(now, until))
                } else {
                    0.
                }
            },
            |l| {
                if i == 0 {
                    l.paced_demand(now, until, personal)
                } else {
                    l.max_demand(now, until.min(now + HOUR))
                }
            },
        );
        // Release the reserve as we reach the spending window.
        let reserve = if i == 0 {
            ULTRA_RESERVE * ((until - now) as f64 / (6 * HOUR) as f64).clamp(0., 1.)
        } else {
            0.
        };
        100. - w.used - floor.max(forecast) - reserve
    });
    let soon = usize::from(max.reset <= ultra.reset);
    // Can Ultra carry all the work until then, with two points to spare?
    let ultra_covers = |until: i64| {
        let work = p.map_or(0., |p| p.demand(now, until.min(ultra.reset)))
            + load.map_or(0., |l| l.extra(now));
        100. - ultra.used >= 2. + work
    };
    // More chats on a Max window in deficit would soon hit its cap and stop
    // every chat there. Waiting clears the deficit, so weekly pace can give way.
    let spare_session =
        personal.max_running_fast(now) && personal.session.is_some_and(|s| ultra_covers(s.reset));
    // Max's leftovers expire before Ultra's. Don't stretch them to the reset
    // when Ultra can take over whenever they run out.
    let spend_max = max.reset < ultra.reset && ultra_covers(max.reset);
    let rescue = load.and_then(|l| l.rescue(now, weeks, personal, gaps[0]));
    let dest = if let Some(dest) = rescue {
        dest
    } else if spare_session {
        0
    } else if spend_max || (gaps[0] < 0. && gaps[1] < 0. && load.is_none()) {
        1
    } else if gaps[0] < 0. && gaps[1] < 0. {
        let pressure = |i: usize| gaps[i] / (weeks[i].reset - now - PACED_LEAD).max(HOUR) as f64;
        usize::from(pressure(0) <= pressure(1))
    } else if gaps[0] < 0. {
        1
    } else if gaps[1] < 0. {
        0
    } else {
        soon
    };
    let waste = dest == soon
        && weeks[dest].reset <= now + 2 * HOUR
        && load.is_some_and(|l| {
            if dest == 1 && !l.can_move_to_max(now, weeks[dest].reset, personal) {
                return false;
            }
            let (mine, external, fixed) = l.demand(now, weeks[dest].reset);
            let all = if dest == 0 {
                mine + external + l.extra(now)
            } else {
                fixed + mine / l.ratio
            };
            l.has_chats(1 - dest) && 100. - weeks[dest].used - all >= 2.
        });
    Decision {
        choice: if dest == 0 { -1 } else { 1 },
        reason: "paced-reset",
        move_by: (rescue.is_some() || waste).then_some(weeks[soon].reset),
    }
}

// Priority applies only after session affinity and cooldowns.
fn decide(
    mode: Routing,
    max: &Limits,
    other: &Limits,
    now: i64,
    pattern: Option<&Pattern>,
) -> Result<Decision> {
    let (mut personal, shared) = (max.available(now)?, other.available(now)?);
    // CLIProxy already skips an account that used up its five-hour limit, but its
    // chats only leave before the reset if the other one is preferred. So keep
    // comparing the plans instead of calling the limited one unwanted.
    let waiting = personal.is_none() && shared.is_some() && max.current_week(now)?.used < 100.;
    if waiting {
        personal = max.weekly;
    }
    let (choice, reason) = match (personal, shared) {
        (None, None) => (0, "both-limited"),
        (None, Some(_)) => (-1, "max-limited"),
        (Some(_), None) => (1, "ultra-limited"),
        (Some(m), Some(u)) if mode == Routing::PacedReset => {
            let plans = [other.planned(now), max.planned(now)];
            let [ultra, personal] = [plans[0].current_week(now)?, plans[1].current_week(now)?];
            // A banked refill shortens the week that this balance must cover.
            let spans = [ultra.reset - u.reset, personal.reset - m.reset]
                .map(|moved| (PACED_WEEK + moved).max(1));
            let mut decision = paced_reset(now, ultra, personal, &plans[1], pattern, spans);
            if waiting {
                decision.move_by = None;
            }
            return Ok(decision);
        }
        _ if mode == Routing::UltraFirst => (-1, "manual"),
        _ if mode == Routing::MaxFirst => (1, "manual"),
        _ => (0, "soonest-reset"),
    };
    Ok(Decision {
        choice,
        reason,
        move_by: None,
    })
}

fn claude_limits(body: &Value) -> Result<Limits> {
    let mut limits = Limits {
        banked: banked(&body["cedar_ember"]),
        ..Limits::default()
    };
    let mut add = |name: &str, data: &Value| {
        let used = data["percent_precise"]
            .as_f64()
            .or_else(|| data["percent"].as_f64())
            .or_else(|| data["utilization"].as_f64())?;
        if name == "session" && data["resets_at"].is_null() {
            limits.idle = true;
            return None;
        }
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

// Quota readings must survive a change to this undocumented field.
fn banked(offers: &Value) -> Vec<Banked> {
    if offers["eligible"] == false {
        return vec![];
    }
    let Some(grants) = offers["grants"].as_array() else {
        eprintln!("Pace: Claude usage has no banked reset list; showing none");
        return vec![];
    };
    let parse = |g: &Value| {
        Some(Banked {
            label: g["label"].as_str()?.to_owned(),
            left: g["resets_left"].as_u64()?,
            ends: DateTime::parse_from_rfc3339(g["ends_at"].as_str()?)
                .ok()?
                .timestamp(),
            weekly: g["clears"].as_array()?.iter().any(|c| c == "seven_day"),
        })
    };
    let mut banked = vec![];
    for grant in grants {
        match parse(grant) {
            Some(b) if b.left > 0 => banked.push(b),
            Some(_) => {}
            None => eprintln!("Pace: skipping an unreadable banked reset"),
        }
    }
    banked.sort_by_key(|b| b.ends);
    banked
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
        let mut response: Value = self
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
            None => response["body"].take(),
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
        // Claude Code's query for including banked resets.
        let url = format!("{CLAUDE_USAGE}?cedar_ember=1");
        claude_limits(&self.claude(auth_index(file)?, &url)?)
    }

    // CLIProxy can't see a banked reset. It would keep avoiding a plan that
    // had hit its limit for hours.
    fn end_cooldown(&self, file: &Value) -> Result<()> {
        self.agent
            .post(format!("{URL}/v0/management/reset-quota"))
            .header("Authorization", &self.bearer)
            .send_json(json!({"auth_index":auth_index(file)?}))?;
        Ok(())
    }

    fn account(
        &self,
        file: &Value,
        history: &mut History,
        direct: &direct::Activity,
        now: i64,
        previous: Option<(&Value, i64)>,
    ) -> Result<Value> {
        let mut measured = now;
        let (plan, price, mut limits) = if file["provider"] == "claude" {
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
            let tier = history.profile.as_ref().map(|(_, s)| s.as_str());
            let (_, plan, price) = CLAUDE_PLANS
                .into_iter()
                .find(|(name, ..)| tier == Some(*name))
                .context("unknown Claude plan; check the weekly weight")?;
            // A confirmed weekly cap cannot be spent down further. Recheck
            // periodically for provider corrections, and immediately at reset.
            let limits =
                match previous.and_then(|(row, checked)| capped_limits(row, plan, checked, now)) {
                    Some((limits, at)) => {
                        measured = at;
                        limits
                    }
                    None => self.claude_usage(file)?,
                };
            if previous.is_some_and(|(row, _)| used_banked_reset(row, &limits)) {
                match self.end_cooldown(file) {
                    Ok(()) => eprintln!("Pace: {plan} used a banked reset; ended its cooldown"),
                    Err(e) => eprintln!(
                        "Pace: {plan} used a banked reset, but CLIProxy may still avoid it: {e:#}"
                    ),
                }
            }
            (plan, price, limits)
        } else {
            let id = file["id_token"]["chatgpt_account_id"]
                .as_str()
                .context("missing ChatGPT account ID")?;
            let header = json!({"Authorization":"Bearer $TOKEN$", "Chatgpt-Account-Id":id, "User-Agent":"codex-tui/0.177.4"});
            let body = self.get(auth_index(file)?, CODEX_USAGE, &header)?;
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
        // Only Claude's own reading confirms a cap. A header from just before
        // a banked reset must not be reused as one.
        let capped = limits.weekly.is_some_and(|w| w.used >= 100.);
        // Learn from the same five-hour signals used for live routing,
        // even when the OAuth endpoint only returns weekly windows.
        if file["provider"] == "claude" && measured == now {
            limits.merge_signals(file, measured, now);
        }
        history.windowed = limits.windowed();
        let week = limits.current_week(now)?;
        let rate = history.observe(now, week);
        history.traffic.record(now, file);
        let session_cost = history.session_cost.observe(now, week, limits.session);
        let hermes = if file["provider"] == "claude" {
            insights::hermes_bins(file, now).unwrap_or_else(|e| {
                eprintln!("Pace: Hermes counts unavailable; included in rest: {e:#}");
                None
            })
        } else {
            None
        };
        let mut trace = BTreeMap::new();
        for &(at, w) in &history.samples {
            if (w.reset - week.reset).abs() <= 60 {
                trace.insert(at / HOUR, (at, 100. - w.used));
            }
        }
        Ok(
            json!({"plan":plan,"price":price,"limits":limits,"measured":measured,"capped":capped,
            "split":history.split(week, hermes.as_ref(), direct),
            "recentRequests":history.traffic.recent(now), "sessionCost":session_cost,
            "checks":history.feedback.checks, "error6h":history.feedback.error,
            "accuracy":history.feedback.accuracy(),
            "weekend":rate.as_ref().and_then(|p|p.weekend),
            "observedActive":history.samples.iter().any(|(t,w)| *t>=now-DAY && w.used<100.),
            "daily":rate.as_ref().map(|p|p.daily), "sampleSeconds":rate.as_ref().map(|p|p.seconds),
            "hourly":rate.map(|p|p.hourly),"trace":trace.into_values().collect::<Vec<_>>()}),
        )
    }
}

fn capped_limits(row: &Value, plan: &str, checked: i64, now: i64) -> Option<(Limits, i64)> {
    let at = row["measured"].as_i64().unwrap_or(checked);
    if row["plan"] != plan || row["capped"] != true || !(0..1800).contains(&(now - at)) {
        return None;
    }
    let mut limits = Limits::deserialize(&row["limits"]).ok()?;
    limits.current_week(now).ok()?;
    // A banked reset can end the cap at any moment.
    if limits.banked.iter().any(|b| b.weekly && b.ends > now) {
        return None;
    }
    // An expired window leaves the next one unstarted.
    limits.idle |= limits.session.is_some_and(|w| w.reset <= now);
    limits.session = limits.session.filter(|w| w.reset > now);
    limits.scoped.retain(|_, w| w.reset > now);
    Some((limits, at))
}

fn used_banked_reset(row: &Value, limits: &Limits) -> bool {
    let Ok(old) = Limits::deserialize(&row["limits"]) else {
        return false;
    };
    let left = |l: &Limits| l.banked.iter().map(|b| b.left).sum::<u64>();
    left(limits) < left(&old)
        && old
            .weekly
            .zip(limits.weekly)
            .is_some_and(|(a, b)| (a.reset - b.reset).abs() <= 60 && b.used < a.used)
}

fn auth_index(file: &Value) -> Result<&str> {
    file["auth_index"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing CLIProxy auth index")
}

fn credentials(dir: &std::path::Path) -> Result<(Gateway, Vec<Value>)> {
    let keys = util::read(dir.join("keys.env"))?;
    // Reject old workstation credentials before querying or mutating state.
    key(&keys, "CLIPROXY_LAPTOP_KEY=")?;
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

// A running but unexhausted window is not evidence that it caused the failure.
pub fn claude_reset() -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let reset = api::Client::configured(&dir)?
        .context("local mode uses the native Claude login")?
        .claude_reset()?
        .context("no exhausted five-hour window on a Claude account")?;
    println!("{reset}");
    Ok(())
}

fn session_reset(dir: &std::path::Path) -> Result<Option<i64>> {
    let (gateway, mut files) = credentials(dir)?;
    files.retain(|f| f["provider"] == "claude" && f["disabled"] != true);
    ensure!(!files.is_empty(), "no active Claude account");
    let now = Utc::now().timestamp();
    let rejected = files
        .iter()
        .filter_map(|f| exhausted_reset(quota_signal(f, "5h", now), now))
        .min();
    if rejected.is_some() {
        return Ok(rejected);
    }
    eprintln!("CLIProxy has no confirmed five-hour rejection; checking Claude usage");
    let mut reset = None;
    let mut failure = None;
    for file in &files {
        match gateway.claude_usage(file) {
            Ok(limits) => {
                let at = exhausted_reset(limits.session, now);
                reset = reset.into_iter().chain(at).min();
            }
            Err(e) => failure = Some(e),
        }
    }
    match failure {
        Some(e) if reset.is_none() => Err(e),
        _ => Ok(reset),
    }
}

type Counts = BTreeMap<i64, u32>;

fn account_digest(id: &Value) -> Option<String> {
    id.as_str()
        .filter(|s| !s.is_empty())
        .map(|s| format!("{:x}", Sha256::digest(s)))
}

fn account_id(key: &str) -> &str {
    key.split_once(':').map_or("", |(_, id)| id)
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
    Some(format!("{index}:{}", account_digest(identity)?))
}

pub fn route_claude(mode: Routing) -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let client = api::Client::configured(&dir)?
        .context("local mode uses native logins; Claude routing is available on Predator only")?;
    println!("{}", client.set_mode(mode)?);
    Ok(())
}

fn apply_priority(dir: &std::path::Path, mode: Routing) -> Result<i64> {
    let (gateway, files) = credentials(dir)?;
    let snapshot = util::load_json(&dir.join("pace-report.json"))?;
    gateway.reconcile(dir, &files, &snapshot, mode)
}

impl Gateway {
    fn reconcile(
        &self,
        dir: &std::path::Path,
        files: &[Value],
        snapshot: &Value,
        mode: Routing,
    ) -> Result<i64> {
        let active = files
            .iter()
            .filter(|f| f["provider"] == "claude" && f["disabled"] != true);
        let max = active
            .clone()
            .find(|f| f["name"] == "claude-native.json")
            .context("no active linked Claude account")?;
        let mut others = active.filter(|f| f["name"] != max["name"]);
        let other = others.next().context("no active second Claude account")?;
        ensure!(
            others.next().is_none(),
            "Claude priority policy expects two active subscriptions"
        );
        ensure!(
            other["priority"].as_i64().unwrap_or(0) == 0,
            "expected default priority on second Claude subscription"
        );

        // Reuse identity-checked readings and advance them with fresh headers.
        let now = Utc::now().timestamp();
        let limits = |file: &Value| -> Result<Limits> {
            let read = cached_row(snapshot, file, now).map_or(0, read_at);
            let mut limits = cached_limits(snapshot, file, now).unwrap_or_default();
            limits.merge_signals(file, read, now);
            if limits.weekly.is_none() {
                eprintln!(
                    "CLIProxy: no current weekly reset in Pace or response headers; checking Claude usage"
                );
                limits = self.claude_usage(file)?;
                limits.merge_signals(file, now, now);
            }
            Ok(limits)
        };
        let mirror: Value = util::load_json(&dir.join("auth/claude-native.json"))?;
        let mut permit = None;
        let mut expiry = None;
        let mut reason = "soonest-reset";
        let priority = match mode {
            Routing::SoonestReset => 0,
            _ => {
                let rows = [other, max].map(|file| cached_row(snapshot, file, now));
                let linked = limits(max)?;
                let second = limits(other)?;
                let price = |row: Option<&Value>| row.and_then(|r| r["price"].as_u64());
                // Either login can take either role. Manual modes name a plan, so
                // for them only the size counts.
                let limited = |l: &Limits| mode == Routing::PacedReset && l.windowed();
                let prices = price(rows[0]).zip(price(rows[1]));
                ensure!(
                    prices.is_some() || limited(&linked) != limited(&second),
                    "cannot tell the Claude plans apart until both have a usage reading"
                );
                let prices = prices.unwrap_or_default();
                let swap = comes_first((limited(&linked), prices.1), (limited(&second), prices.0));
                let (first, windowed, row) = if swap {
                    (&linked, &second, rows[1])
                } else {
                    (&second, &linked, rows[0])
                };
                let pattern = row
                    .filter(|row| mode == Routing::PacedReset && row["hourly"].is_array())
                    .map(Pattern::deserialize)
                    .transpose()?;
                let decision = decide(mode, windowed, first, now, pattern.as_ref())?;
                let priority = if swap {
                    -decision.choice
                } else {
                    decision.choice
                };
                reason = decision.reason;
                if priority == -1 && mode == Routing::PacedReset {
                    expiry = Some((now + 300).min(second.current_week(now)?.reset));
                }
                if let Some(reset) = decision.move_by
                    && max["unavailable"] != true
                    && other["unavailable"] != true
                    && rows.iter().all(Option::is_some)
                {
                    let checked = snapshot["report"]["checked"]
                        .as_i64()
                        .context("missing meter timestamp")?;
                    let second_id = other["id"]
                        .as_str()
                        .context("missing second Claude credential ID")?;
                    if (0..360).contains(&(now - checked)) {
                        let linked_id = max["id"]
                            .as_str()
                            .context("missing linked Claude credential ID")?;
                        let (source, target) = if priority == 1 {
                            (second_id, linked_id)
                        } else {
                            (linked_id, second_id)
                        };
                        permit = Some(json!({"source":source, "target":target,
                            "reset":reset, "checked":checked, "expires":reset.min(now+90).min(checked+360),
                            "max_bytes":256*1024}));
                    }
                }
                priority
            }
        };
        // The management listing omits custom metadata. Explicitly revoke a
        // previous permit even if a manual mode keeps the same priority.
        let permit = permit.unwrap_or(Value::Null);
        let previous = mirror["pace_until"].as_i64();
        let renew = match (previous, expiry) {
            (Some(old), Some(end)) => old <= now + 120 || old > end,
            _ => previous != expiry,
        };
        if max["priority"].as_i64().unwrap_or(0) != priority
            || mirror["pace_transfer"] != permit
            || renew
        {
            self.agent
                .patch(format!("{URL}/v8/management/credentials/fields"))
                .header("Authorization", &self.bearer)
                .send_json(
                    json!({"name":max["name"], "priority":priority, "pace_transfer":permit,
                "pace_until":expiry}),
                )?;
            eprintln!(
                "CLIProxy: linked account priority {priority}, transfer permitted: {}",
                !permit.is_null()
            );
        }
        if let Err(e) = insights::decision(dir, now, mode, priority, reason, !permit.is_null()) {
            eprintln!("Pace: decision history unavailable: {e:#}");
        }
        Ok(priority)
    }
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

fn read_at(row: &Value) -> i64 {
    row["measured"].as_i64().unwrap_or_default()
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
    let mode: Routing = util::load_json(&dir.join("claude-routing.json"))?;
    report["routing"] = json!(mode);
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
            limits.merge_signals(file, read_at(row), now);
            if row["native"] == true {
                let mirror: Value = util::load_json(&dir.join("auth/claude-native.json"))?;
                if mirror["pace_until"].as_i64().is_some_and(|end| end <= now) {
                    row["priority"] = json!(1);
                }
            }
            row["limits"]["session"] = json!(limits.session);
            row["limits"]["weekly"] = json!(limits.weekly);
        }
    }
    Ok(report)
}

pub fn report() -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let mut report = match api::Client::configured(&dir)? {
        Some(client) => client.report()?,
        None => {
            println!("{}", json!({"gateway":"Local","accounts":[]}));
            return Ok(());
        }
    };
    report["gateway"] = json!("Predator");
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
fn matches_report(snapshot: &Value, keys: &[Option<String>], now: i64, ttl: i64) -> bool {
    let report = &snapshot["report"];
    report["checked"]
        .as_i64()
        .is_some_and(|at| (0..ttl).contains(&(now - at)))
        && report["accounts"]
            .as_array()
            .is_some_and(|rows| rows.len() == keys.len())
        && snapshot["keys"].as_array().is_some_and(|saved| {
            saved.len() == keys.len()
                && saved
                    .iter()
                    .zip(keys)
                    .all(|(a, b)| b.as_ref().is_some_and(|key| a == key))
        })
}

// Predator has one writer. Share a credential listing, HTTP connection pool
// and snapshot between collection and routing. A manual edit during a slow
// provider request wins and already applied its own priority.
pub fn collect() -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let path = dir.join("claude-routing.json");
    let before: Routing = util::load_json(&path)?;
    let (gateway, files, snapshot) = read_meters(&dir, before)?;
    let _lock = super::lock_claude(&dir)?;
    let mode: Routing = util::load_json(&path)?;
    if mode == before {
        gateway.reconcile(&dir, &files, &snapshot, mode)?;
    }
    Ok(())
}

fn read_meters(dir: &std::path::Path, mode: Routing) -> Result<(Gateway, Vec<Value>, Value)> {
    // Reuse recent readings across controller ticks until a window resets.
    let lock = std::fs::File::create(dir.join("pace.lock"))?;
    lock.lock()?;
    let now = Utc::now().timestamp();
    let cache = dir.join("pace-report.json");
    let (gateway, files) = subscriptions(dir)?;
    let keys: Vec<_> = files.iter().map(history_key).collect();
    let saved: Value = util::load_json(&cache)?;
    if matches_report(&saved, &keys, now, 240)
        && saved["report"]["accounts"].as_array().is_some_and(|rows| {
            rows.iter().all(|row| {
                row["limits"]["weekly"]["reset"]
                    .as_i64()
                    .is_some_and(|at| at > now)
            })
        })
    {
        return Ok((gateway, files, saved));
    }
    let path = dir.join("pace-history.json");
    let mut history: BTreeMap<String, History> = util::load_json(&path)?;
    let devices = direct::load(dir, now);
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
            .and_then(|key| {
                let previous =
                    cached_row(&saved, file, now).zip(saved["report"]["checked"].as_i64());
                let direct = direct::activity(&devices, key);
                gateway.account(
                    file,
                    history.entry(key.clone()).or_default(),
                    &direct,
                    now,
                    previous,
                )
            })
            .unwrap_or_else(|e| {
                eprintln!("Pace: {provider} quota unavailable: {e:#}");
                json!({"unavailable":true})
            });
        row["provider"] = json!(provider);
        row["name"] = json!(name);
        rows.push(row);
    }
    if let Err(e) = insights::enrich(dir, &mut rows, &keys, &mut history, now) {
        eprintln!("Pace: optional usage diagnostics unavailable: {e:#}");
    }
    workload::attach(&mut rows, &keys, &history, now);
    weekly::record(&mut rows, &keys, &mut history, now, mode);
    util::atomic_write(&path, &serde_json::to_vec(&history)?)?;
    let mut snapshot = json!({"keys":keys,"report":{"checked":now}});
    snapshot["report"]["accounts"] = Value::Array(rows);
    util::atomic_write(&cache, &serde_json::to_vec(&snapshot)?)?;
    Ok((gateway, files, snapshot))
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
    fn roles_follow_the_five_hour_limit_then_the_plan_size() {
        assert!(comes_first((false, 100), (true, 200)));
        assert!(!comes_first((true, 200), (false, 100)));
        assert!(comes_first((true, 200), (true, 100)));
        assert!(!comes_first((false, 100), (false, 200)));
        let history = |tier: usize, windowed| {
            let (_, plan, _) = CLAUDE_PLANS[tier];
            History {
                profile: Some((0, String::new())),
                plan: Some(plan.into()),
                windowed,
                ..Default::default()
            }
        };
        let mut all = BTreeMap::from([
            ("a".to_owned(), history(0, true)),
            ("b".to_owned(), history(1, false)),
            ("codex".to_owned(), History::default()),
        ]);
        let ((first, u), (_, m)) = workload::plans(&all).unwrap();
        assert_eq!((first.as_str(), workload::share(u, m)), ("b", 2.));
        all.get_mut("b").unwrap().windowed = true;
        let ((first, u), (_, m)) = workload::plans(&all).unwrap();
        assert_eq!((first.as_str(), workload::share(u, m)), ("a", 0.5));
    }

    #[test]
    fn capped_reuse_expires_from_measurement_and_never_crosses_resets() {
        let mut row = json!({"plan":"Max", "measured":100, "capped":true, "limits":{
            "weekly":{"used":100., "reset":3000}, "session":{"used":100., "reset":500},
            "scoped":{"Opus":{"used":80., "reset":500}}
        }});
        let (limits, at) = capped_limits(&row, "Max", 1700, 1899).unwrap();
        assert_eq!(at, 100);
        assert!(limits.scoped.is_empty() && limits.session.is_none());
        assert!(limits.windowed());
        assert!(capped_limits(&row, "Ultra", 1700, 1899).is_none());
        assert!(capped_limits(&row, "Max", 1700, 1900).is_none());
        row["limits"]["banked"] = json!([{"label":"Reset", "left":1, "ends":1850, "weekly":true}]);
        assert!(capped_limits(&row, "Max", 1700, 1849).is_none());
        assert!(capped_limits(&row, "Max", 1700, 1850).is_some());
        row["limits"]["weekly"]["reset"] = json!(600);
        assert!(capped_limits(&row, "Max", 500, 600).is_none());
        // A header raised this reading to 100, not Claude's usage.
        row["capped"] = json!(false);
        assert!(capped_limits(&row, "Max", 500, 501).is_none());
    }

    #[test]
    fn fresh_quota_headers_only_advance_matching_windows() {
        let mut limits = Limits {
            weekly: Some(Window {
                used: 35.,
                reset: 50000,
            }),
            session: Some(Window {
                used: 40.,
                reset: 1200,
            }),
            ..Default::default()
        };
        let mut file = json!({"quota":{"signals":{
            "Anthropic-Ratelimit-Unified-7d-Reset":"50003",
            "Anthropic-Ratelimit-Unified-7d-Utilization":"0.5",
            "Anthropic-Ratelimit-Unified-5h-Reset":"1200",
            "Anthropic-Ratelimit-Unified-5h-Utilization":"0.25"
        }}});
        limits.merge_signals(&file, 200, 200);
        assert_eq!(limits.weekly.unwrap().used, 50.);
        assert_eq!(limits.session.unwrap().used, 40.);
        // A rounded header must not replace a more precise reading.
        limits.weekly.as_mut().unwrap().used = 49.3;
        limits.merge_signals(&file, 200, 200);
        assert_eq!(limits.weekly.unwrap().used, 49.3);
        limits.weekly.as_mut().unwrap().used = 49.;
        limits.merge_signals(&file, 200, 200);
        assert_eq!(limits.weekly.unwrap().used, 50.);
        file["quota"]["signals"]["Anthropic-Ratelimit-Unified-7d-Reset"] = json!("9000");
        file["quota"]["signals"]["Anthropic-Ratelimit-Unified-7d-Status"] = json!("rejected");
        file["quota"]["signals"]["Anthropic-Ratelimit-Unified-5h-Status"] = json!("rejected");
        limits.merge_signals(&file, 200, 200);
        assert_eq!(limits.weekly.unwrap().used, 50.);
        assert_eq!(limits.session.unwrap().used, 100.);
    }

    #[test]
    fn old_headers_cannot_undo_a_banked_reset() {
        let file = |at| {
            json!({"quota":{"observed_at":DateTime::from_timestamp(at, 0).unwrap().to_rfc3339(),
            "signals":{
                "Anthropic-Ratelimit-Unified-7d-Reset":"50000",
                "Anthropic-Ratelimit-Unified-7d-Status":"rejected",
                "Anthropic-Ratelimit-Unified-5h-Reset":"12000",
                "Anthropic-Ratelimit-Unified-5h-Utilization":"0.9"
            }}})
        };
        let read = || Limits {
            weekly: Some(Window {
                used: 0.,
                reset: 50000,
            }),
            idle: true,
            ..Default::default()
        };
        let mut limits = read();
        limits.merge_signals(&file(1000), 2000, 2100);
        assert_eq!(limits.weekly.unwrap().used, 0.);
        assert!(limits.session.is_none());
        // The usage endpoint can trail the headers by a few minutes.
        limits.merge_signals(&file(1900), 2000, 2100);
        assert_eq!(limits.weekly.unwrap().used, 100.);
        assert_eq!(limits.session.unwrap().used, 90.);
        // Without a five-hour reading, older headers are the only source.
        let mut limits = read();
        limits.idle = false;
        limits.merge_signals(&file(1000), 2000, 2100);
        assert_eq!(limits.session.unwrap().used, 90.);
    }

    #[test]
    fn only_a_used_banked_reset_ends_the_cooldown() {
        let read = |used, reset, left| {
            json!({"limits":{"scoped":{}, "weekly":{"used":used, "reset":reset},
            "banked":[{"label":"Full", "left":left, "ends":900, "weekly":true}]}})
        };
        let old = read(100., 5000, 1);
        let used =
            |new: Value| used_banked_reset(&old, &Limits::deserialize(&new["limits"]).unwrap());
        assert!(used(read(0., 5001, 0)));
        // Unused, expired while still capped, or a normal weekly reset.
        assert!(!used(read(99., 5000, 1)));
        assert!(!used(read(100., 5000, 0)));
        assert!(!used(read(0., 5000 + 7 * DAY, 0)));
    }

    #[test]
    fn reports_unstarted_sessions_and_unused_banked_resets() -> Result<()> {
        let mut data = json!({"limits":[
            {"kind":"session", "percent":0, "resets_at":null},
            {"kind":"weekly_all", "percent":63, "resets_at":"2026-12-26T01:00:00Z"}
        ], "cedar_ember":{"eligible":true, "grants":[
            {"label":"Full", "resets_left":1, "ends_at":"2026-12-25T07:59:00Z", "clears":["five_hour","seven_day"]},
            {"label":"Used", "resets_left":0, "ends_at":"2027-03-09T07:59:00Z", "clears":["seven_day"]},
            {"label":"Unreadable"}
        ]}});
        let limits = claude_limits(&data)?;
        assert!(limits.idle && limits.session.is_none());
        let full = Banked {
            label: "Full".into(),
            left: 1,
            ends: 1798185540,
            weekly: true,
        };
        assert_eq!(limits.banked, [full]);
        data["cedar_ember"] = Value::Null;
        data["limits"].as_array_mut().unwrap().remove(0);
        let limits = claude_limits(&data)?;
        assert!(!limits.idle && limits.banked.is_empty());
        Ok(())
    }

    #[test]
    fn pacing_spends_the_balance_before_a_banked_reset_expires() -> Result<()> {
        let limits = |used, reset, ends, weekly| Limits {
            weekly: Some(Window { used, reset }),
            banked: vec![Banked {
                label: "Full".into(),
                left: 1,
                ends,
                weekly,
            }],
            ..Limits::default()
        };
        // Max is behind its week, but only has to last until tomorrow.
        let max = |ends, weekly| limits(70., 6 * DAY, ends, weekly);
        let ultra = limits(20., 5 * DAY, 6 * DAY, true);
        let pick =
            |max: &Limits| decide(Routing::PacedReset, max, &ultra, 0, None).map(|d| d.choice);
        assert_eq!(max(DAY, true).refill(0), Some(DAY));
        assert_eq!(pick(&max(DAY, true))?, 1);
        assert_eq!(pick(&max(DAY, false))?, -1);
        // Expired, or not before the real reset: nothing changes.
        assert_eq!(pick(&max(0, true))?, -1);
        assert_eq!(ultra.refill(0), None);
        assert_eq!(max(DAY, true).current_week(0)?.reset, 6 * DAY);
        Ok(())
    }

    #[test]
    fn default_pacing_respects_demand_caps_and_the_final_quarter_hour() -> Result<()> {
        let week = |reset| Limits {
            weekly: Some(Window { used: 50.0, reset }),
            ..Limits::default()
        };
        let paced = |a: &Limits, b: &Limits, now| {
            decide(Routing::default(), a, b, now, None).map(|d| d.choice)
        };
        let mut max = week(3 * DAY);
        assert_eq!(paced(&max, &week(4 * DAY), 0)?, 1);
        assert_eq!(paced(&max, &week(DAY), 0)?, -1);
        let busy = Pattern {
            workload: None,
            daily: 60.,
            seconds: DAY,
            hourly: [2.5; 24],
            weekend: None,
        };
        assert_eq!(
            decide(Routing::default(), &max, &week(DAY), 0, Some(&busy))?.choice,
            1
        );
        let low = Limits {
            weekly: Some(Window {
                used: 99.9,
                reset: 2 * HOUR,
            }),
            ..Default::default()
        };
        assert_eq!(paced(&max, &low, 0)?, 1);
        assert_eq!(paced(&max, &low, HOUR)?, 1);
        assert_eq!(paced(&max, &low, 2 * HOUR - 30 * 60)?, 1);
        assert_eq!(paced(&max, &low, 2 * HOUR - 15 * 60)?, -1);
        assert_eq!(paced(&max, &low, 2 * HOUR - 60)?, -1);
        // Max's last points expire first and Ultra can take over.
        assert_eq!(paced(&low, &max, HOUR)?, 1);
        assert!(paced(&max, &week(0), 0).is_err());
        assert_eq!(
            decide(Routing::MaxFirst, &max, &week(DAY), 0, None)?.choice,
            1
        );
        assert_eq!(
            decide(Routing::UltraFirst, &max, &week(4 * DAY), 0, None)?.choice,
            -1
        );
        max.session = Some(Window {
            used: 100.0,
            reset: 2 * HOUR,
        });
        // Out of its five-hour limit, Max's chats move only if Ultra can carry
        // the work until the reset. With one point left there, they can wait.
        assert_eq!(paced(&max, &week(4 * DAY), 0)?, -1);
        let mut spent = week(4 * DAY);
        spent.weekly.as_mut().unwrap().used = 99.;
        assert_eq!(paced(&max, &spent, 0)?, 1);
        assert_eq!(
            decide(Routing::MaxFirst, &max, &week(4 * DAY), 0, None)?.choice,
            1
        );
        assert_eq!(paced(&max, &week(4 * DAY), 2 * HOUR)?, 1);
        max.weekly.as_mut().unwrap().used = 100.0;
        assert_eq!(paced(&max, &week(4 * DAY), 1000)?, -1);
        assert_eq!(paced(&week(4 * DAY), &max, 2 * DAY)?, 1);
        assert_eq!(
            decide(Routing::MaxFirst, &max, &week(4 * DAY), 0, None)?.choice,
            -1
        );
        Ok(())
    }

    // pace.test.js runs the same cases on the applet's copy of this policy.
    #[test]
    fn picks_the_same_plan_as_the_applet() -> Result<()> {
        #[derive(Deserialize)]
        struct Case {
            name: String,
            mode: Routing,
            first: Limits,
            second: Limits,
            daily: f64,
            workload: Option<Value>,
            expect: String,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!("pace/policy-cases.json"))?;
        for mut case in cases {
            if let Some(load) = &mut case.workload {
                for profile in ["mine", "external", "fixed_max"] {
                    load[profile] = json!(vec![load[profile].clone(); 24]);
                }
            }
            let pattern = Pattern::deserialize(json!({"workload":case.workload,
                "daily":case.daily, "sampleSeconds":DAY, "hourly":vec![case.daily / 24.; 24]}))?;
            let choice = decide(case.mode, &case.second, &case.first, 0, Some(&pattern))?.choice;
            let expected = if case.expect == "first" { -1 } else { 1 };
            assert_eq!(choice, expected, "{}", case.name);
        }
        Ok(())
    }

    #[test]
    fn a_max_session_in_deficit_outranks_weekly_pace() -> Result<()> {
        // Both plans are short for the week and Max would get the chat.
        let pick = |session, ultra| {
            let limits = |used, reset| Limits {
                weekly: Some(Window { used, reset }),
                ..Default::default()
            };
            let max = Limits {
                session: Some(Window {
                    used: session,
                    reset: 2 * HOUR,
                }),
                ..limits(83., 3 * DAY)
            };
            let busy = Pattern {
                workload: None,
                daily: 60.,
                seconds: DAY,
                hourly: [2.5; 24],
                weekend: None,
            };
            decide(
                Routing::PacedReset,
                &max,
                &limits(ultra, 2 * DAY),
                0,
                Some(&busy),
            )
            .map(|d| d.choice)
        };
        // Three of the five hours have passed: 65% is the most Max can use.
        assert_eq!(pick(64., 60.)?, 1);
        assert_eq!(pick(66., 60.)?, -1);
        // Ultra needs five points until the window resets, plus two spare.
        assert_eq!(pick(66., 92.)?, -1);
        assert_eq!(pick(66., 94.)?, 1);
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
