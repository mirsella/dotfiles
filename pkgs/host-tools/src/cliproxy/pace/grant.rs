//! Share promotional balances and recent turn sizes, never API keys or prompts.
use super::{DAY, HOUR, api::Client, home, util};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

type Costs = BTreeMap<String, Vec<f64>>;

fn supported(model: &str) -> bool {
    matches!(
        model,
        "claude-opus-5-5" | "claude-sonnet-5-5" | "claude-haiku-5-5"
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reading {
    at: i64,
    // None is an observed absence of a promotion, not a failed probe.
    description: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Balance<'a> {
    left: f64,
    total: f64,
    checked_at: i64,
    description: &'a str,
    expires: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Credit<'a> {
    #[serde(flatten)]
    balance: Balance<'a>,
    reserved: f64,
    free: f64,
    daily_target: f64,
    daily_spend: Option<f64>,
    unused: Option<f64>,
    prefer_grant: bool,
}

impl Reading {
    fn balance(&self) -> Result<Option<Balance<'_>>> {
        let Some(text) = &self.description else {
            return Ok(None);
        };
        let (amount, date) = text
            .split_once(" left · Expires ")
            .context("unknown grant expiry format")?;
        let expiry = NaiveDate::parse_from_str(date, "%b %e, %Y (UTC)")?;
        let (left, total) = amount
            .split_once(" of ")
            .context("unknown grant amount format")?;
        let dollars = |s: &str| -> Result<f64> {
            Ok(s.strip_prefix('$')
                .context("not USD")?
                .replace(',', "")
                .parse()?)
        };
        let (left, total) = (dollars(left)?, dollars(total)?);
        ensure!(
            total.is_finite() && total > 0. && (0.0..=total).contains(&left),
            "invalid grant amount"
        );
        Ok(Some(Balance {
            left,
            total,
            checked_at: self.at * 1000,
            description: text,
            expires: expiry.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp(),
        }))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    reading: Option<Reading>,
    costs: Costs,
}

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    reading: Option<Reading>,
    // A replacement snapshot per authenticated device, not an append on
    // every timer tick. Never send the combined samples back as local costs.
    samples: [Option<(i64, Costs)>; 2],
    #[serde(default)]
    balances: BTreeMap<i64, f64>,
    #[serde(default)]
    turns: BTreeMap<String, Turn>,
}

#[derive(Serialize, Deserialize)]
struct Turn {
    at: i64,
    amount: f64,
    finished: bool,
}

#[derive(Serialize, Deserialize, clap::Subcommand)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum Claim {
    /// Reserve one turn's estimated cost across both workstations.
    Reserve { id: String, usual: f64, median: f64 },
    /// Replace a reservation with the actual cost until the next reading.
    Settle { id: String, spent: f64 },
}

impl Ledger {
    fn update(
        dir: &Path,
        now: i64,
        change: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<Value> {
        let lock = fs::File::create(dir.join("pace-grant.lock"))?;
        lock.lock()?;
        let path = dir.join("pace-grant.json");
        let mut ledger: Self = util::load_json(&path)?;
        ledger.prune(now);
        let result = change(&mut ledger)?;
        util::store_json(&path, &ledger)?;
        Ok(result)
    }

    fn pending(&self, now: i64) -> f64 {
        self.turns
            .values()
            .filter(|turn| self.counts(turn, now))
            // f64::sum starts at -0.0, which renders an empty ledger as $-0.00.
            .fold(0., |total, turn| total + turn.amount)
    }

    fn counts(&self, turn: &Turn, now: i64) -> bool {
        if turn.finished {
            self.reading.as_ref().is_none_or(|r| r.at <= turn.at) && now - turn.at < 6 * HOUR
        } else {
            now - turn.at < 3 * HOUR
        }
    }

    fn prune(&mut self, now: i64) {
        let mut turns = std::mem::take(&mut self.turns);
        turns.retain(|_, t| self.counts(t, now));
        self.turns = turns;
        self.balances.retain(|at, _| now - *at <= 7 * DAY);
    }

    fn costs(&self, now: i64, exclude: Option<usize>) -> Costs {
        let mut all = Costs::new();
        for (i, sample) in self.samples.iter().enumerate() {
            if let Some((at, costs)) = sample
                && Some(i) != exclude
                && now - at < 28 * DAY
            {
                for (id, values) in costs {
                    all.entry(id.clone()).or_default().extend(values);
                }
            }
        }
        all
    }

    fn credit(&self, now: i64) -> Result<Option<Credit<'_>>> {
        let Some(reading) = &self.reading else {
            return Ok(None);
        };
        let Some(balance) = reading.balance()? else {
            return Ok(None);
        };
        if now - reading.at >= 6 * HOUR || now >= balance.expires + DAY {
            return Ok(None);
        }
        let reserved = self.pending(now);
        let free = (balance.left - reserved).max(0.);
        // Aim for the start of the named UTC day: the grant has no exact expiry time.
        let seconds = (balance.expires - now).max(0);
        let days = seconds as f64 / DAY as f64;
        let daily_spend = self.balances.first_key_value().and_then(|(at, start)| {
            let span = reading.at - at;
            (span >= 6 * HOUR).then(|| (start - balance.left).max(0.) * DAY as f64 / span as f64)
        });
        let unused = daily_spend.map(|rate| (free - rate * days).max(0.));
        Ok(Some(Credit {
            balance,
            reserved,
            free,
            daily_spend,
            unused,
            daily_target: free / days.max(1.),
            prefer_grant: free > 0. && (seconds <= DAY || unused.is_some_and(|v| v >= 0.01)),
        }))
    }
}

pub(super) fn claim(dir: &Path, device: usize, action: Claim, now: i64) -> Result<Value> {
    let id = match &action {
        Claim::Reserve { id, .. } | Claim::Settle { id, .. } => id,
    };
    ensure!(
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid grant turn id"
    );
    let key = format!("{device}:{id}");
    Ledger::update(dir, now, |ledger| {
        Ok(match action {
            Claim::Reserve { usual, median, .. } => {
                ensure!(
                    (0.0..=usual).contains(&median) && usual.is_finite(),
                    "invalid cost estimate"
                );
                if let Some(old) = ledger.turns.get(&key) {
                    ensure!(!old.finished, "grant turn already settled");
                    return Ok(json!({"reserve":old.amount}));
                }
                let Some(credit) = ledger.credit(now)? else {
                    return Ok(json!({"hold":"no current promotional balance"}));
                };
                let free = credit.free;
                let amount = if credit.prefer_grant && median > 0. {
                    median
                } else {
                    usual
                };
                // A new model must still claim some credit before its first sample.
                let amount = amount.max(0.01);
                if amount > free {
                    return Ok(
                        json!({"hold":format!("has ${free:.2} free across both machines; this turn needs ${amount:.2}")}),
                    );
                }
                ledger.turns.insert(
                    key,
                    Turn {
                        at: now,
                        amount,
                        finished: false,
                    },
                );
                json!({"reserve":amount})
            }
            Claim::Settle { spent, .. } => {
                ensure!(spent.is_finite() && spent >= 0., "invalid cost");
                let turn = ledger
                    .turns
                    .get_mut(&key)
                    .context("unknown or expired grant reservation")?;
                if !turn.finished {
                    *turn = Turn {
                        at: now,
                        amount: spent,
                        finished: true,
                    };
                }
                json!({"settled":true})
            }
        })
    })
}

pub fn send(action: Claim) -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let client = Client::predator(&dir, super::super::local_agent())?;
    println!("{}", client.put("grant/turn", action)?);
    Ok(())
}

pub(super) fn summary(dir: &Path, now: i64) -> Result<Option<Value>> {
    let ledger: Ledger = util::load_json(&dir.join("pace-grant.json"))?;
    let Some(credit) = ledger.credit(now)? else {
        return Ok(None);
    };
    let mut grant = serde_json::to_value(credit)?;
    grant["costs"] = json!(ledger.costs(now, None));
    Ok(Some(grant))
}

pub(super) fn store(dir: &Path, device: usize, update: Update, now: i64) -> Result<Value> {
    for (model, costs) in &update.costs {
        ensure!(
            supported(model)
                && costs.len() <= 25
                && costs.iter().all(|v| v.is_finite() && *v >= 0.),
            "invalid grant turn costs"
        );
    }
    Ledger::update(dir, now, |ledger| {
        if let Some(reading) = update.reading {
            ensure!(
                (-30..600).contains(&(now - reading.at)),
                "stale grant update"
            );
            let credit = reading.balance()?;
            if ledger
                .reading
                .as_ref()
                .is_none_or(|old| old.at < reading.at)
            {
                if let Some(credit) = credit {
                    if let Some(old) = &ledger.reading
                        && let Some(previous) = old.balance()?
                        && (previous.expires != credit.expires || previous.left < credit.left)
                    {
                        ledger.balances.clear();
                    }
                    ledger.balances.insert(reading.at, credit.left);
                } else {
                    ledger.balances.clear();
                }
                ledger.reading = Some(reading);
            }
        }
        ledger.samples[device] = Some((now, update.costs));
        let credit = ledger.credit(now)?.map(|c| json!(c)).or_else(|| {
            ledger
                .reading
                .as_ref()
                .filter(|r| r.description.is_none())
                .map(|r| json!({"checkedAt":r.at*1000,"left":0,"total":0}))
        });
        Ok(json!({"credit":credit,"peer":ledger.costs(now,Some(device)),"at":now}))
    })
}

fn probe() -> Result<Reading> {
    let at = Utc::now().timestamp();
    let data: Value = serde_json::from_slice(&util::command_output(
        Command::new(home()?.join(".local/bin/codexbar")).args([
            "usage",
            "--provider",
            "claudeplatform",
            "--json",
        ]),
    )?)?;
    let usage = &data[0]["usage"];
    ensure!(
        data[0]["provider"] == "claudeplatform" && usage.is_object(),
        "missing Claude Platform balance"
    );
    let updated = DateTime::parse_from_rfc3339(
        usage["updatedAt"]
            .as_str()
            .context("missing grant timestamp")?,
    )?
    .timestamp();
    ensure!(
        (-60..300).contains(&(at - updated)),
        "stale CodexBar reading"
    );
    let description = if usage["primary"].is_null() {
        None
    } else {
        Some(
            usage["primary"]["resetDescription"]
                .as_str()
                .context("missing promotional tranche")?
                .to_owned(),
        )
    };
    Ok(Reading {
        at: at.min(updated),
        description,
    })
}

pub fn sync() -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let Some(client) = Client::configured(&dir)? else {
        return Ok(());
    };
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or(home()?.join(".local/state"))
        .join("opencode/anthropic-grant-fallback");
    // The local history outlives the grant's current model list.
    let mut costs: Costs = util::load_json(&state.join("costs.json"))?;
    costs.retain(|model, _| supported(model));
    let grant: Value = client.get("grant")?;
    let fresh = grant["checkedAt"]
        .as_i64()
        .is_some_and(|at| (0..270_000).contains(&(Utc::now().timestamp_millis() - at)));
    let reading = if fresh { None } else { Some(probe()?) };
    let shared = client.put("grant", Update { reading, costs })?;
    fs::create_dir_all(&state)?;
    util::store_json(&state.join("shared.json"), &shared)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_turns_settle_once_and_expiring_surplus_prefers_typical_cost() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dir = dir.path();
        let t = 1797514442;
        let update = |at| Update {
            reading: Some(Reading {
                at,
                description: Some("$5 of $200 left · Expires Jan 3, 2027 (UTC)".into()),
            }),
            costs: Costs::new(),
        };
        store(dir, 0, update(t), t)?;
        let reserve = || Claim::Reserve {
            id: "a".repeat(32),
            usual: 4.,
            median: 2.,
        };
        let settle = |spent| Claim::Settle {
            id: "a".repeat(32),
            spent,
        };
        let results = std::thread::scope(|s| {
            let a = s.spawn(|| claim(dir, 0, reserve(), t));
            let b = claim(dir, 1, reserve(), t);
            [a.join().unwrap().unwrap(), b.unwrap()]
        });
        let owner = usize::from(results[0]["hold"].is_string());
        assert_eq!(results[owner]["reserve"], 4.);
        assert!(results[1 - owner]["hold"].is_string());
        assert!(claim(dir, 1 - owner, settle(0.), t).is_err());
        claim(dir, owner, settle(2.), t + 1)?;
        claim(dir, owner, settle(0.), t + 2)?;
        assert_eq!(summary(dir, t + 2)?.unwrap()["reserved"], 2.);
        let later = t + 7 * HOUR;
        store(dir, 0, update(later), later)?;
        let summary_now = summary(dir, later)?.unwrap();
        assert_eq!(summary_now["reserved"], 0.);
        assert_eq!(summary_now["unused"], 5.);
        assert_eq!(claim(dir, 0, reserve(), later)?["reserve"], 2.);
        assert_eq!(claim(dir, 1, reserve(), later)?["reserve"], 2.);
        store(dir, 1, update(later + 60), later + 60)?;
        assert_eq!(summary(dir, later + 60)?.unwrap()["reserved"], 4.);
        assert_eq!(summary(dir, later + 3 * HOUR)?.unwrap()["reserved"], 0.);
        Ok(())
    }

    #[test]
    fn two_devices_replace_samples_without_reverting_newer_credit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let at = 1797514442;
        let update = |at, left, cost| Update {
            reading: Some(Reading {
                at,
                description: Some(format!(
                    "${left} of $200.00 left · Expires Jan 3, 2027 (UTC)"
                )),
            }),
            costs: Costs::from([("claude-opus-5-5".into(), vec![cost])]),
        };
        store(dir.path(), 0, update(at, "20.50", 4.), at)?;
        store(dir.path(), 1, update(at - 1, "21.00", 6.), at)?;
        let reply = store(dir.path(), 0, update(at, "20.50", 5.), at)?;
        assert_eq!(reply["peer"]["claude-opus-5-5"], json!([6.]));
        let g = summary(dir.path(), at)?.unwrap();
        assert_eq!(g["left"], 20.5);
        assert_eq!(g["costs"]["claude-opus-5-5"], json!([5., 6.]));
        assert!(summary(dir.path(), at + 6 * HOUR)?.is_none());
        assert!(store(dir.path(), 0, update(at + 1, "201", 5.), at).is_err());
        Ok(())
    }
}
