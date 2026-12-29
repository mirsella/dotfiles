//! Share promotional balances and turn reservations, never API keys or prompts.
use super::{DAY, HOUR, api::Client, home, util};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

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
}

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    reading: Option<Reading>,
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
    /// Reserve one turn's fixed cost across both workstations.
    Reserve { id: String, amount: f64 },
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

    fn credit(&self, now: i64) -> Result<Option<Credit<'_>>> {
        let Some(reading) = &self.reading else {
            return Ok(None);
        };
        let Some(balance) = reading.balance()? else {
            return Ok(None);
        };
        if now - reading.at >= 6 * HOUR || now >= balance.expires {
            return Ok(None);
        }
        let reserved = self.pending(now);
        let free = (balance.left - reserved).max(0.);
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
        }))
    }

    /// Report the current balance, or a fresh reading with no promotion as $0.
    fn shown(&self, now: i64) -> Result<Option<Value>> {
        if let Some(credit) = self.credit(now)? {
            return Ok(Some(serde_json::to_value(credit)?));
        }
        Ok(self
            .reading
            .as_ref()
            .filter(|r| r.description.is_none() && now - r.at < 6 * HOUR)
            .map(|r| json!({"checkedAt":r.at*1000,"left":0,"total":0})))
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
            Claim::Reserve { amount, .. } => {
                ensure!(
                    amount.is_finite() && amount > 0.,
                    "invalid turn reservation"
                );
                if let Some(old) = ledger.turns.get(&key) {
                    ensure!(!old.finished, "grant turn already settled");
                    return Ok(json!({"reserve":old.amount}));
                }
                let Some(credit) = ledger.credit(now)? else {
                    return Ok(json!({"hold":"no current promotional balance"}));
                };
                let free = credit.free;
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
    ledger.shown(now)
}

pub(super) fn store(dir: &Path, update: Update, now: i64) -> Result<Value> {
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
        Ok(json!({"credit":ledger.shown(now)?,"at":now}))
    })
}

// The overall prepaid balance includes purchases. Only a subscription grant in
// promo_tranches is usable, and an unreadable response is not a zero balance.
fn promotion(credits: &Value, at: i64) -> Result<Reading> {
    ensure!(
        credits["currency"] == "USD" && credits["balance"]["credits"]["exponent"] == 2,
        "expected Claude Console balances in USD cents"
    );
    let mut next = None;
    for grant in credits["promo_tranches"]
        .as_array()
        .context("missing Claude promotions")?
    {
        if grant["program_id"] != "subscription_api_credit" {
            continue;
        }
        let left = grant["remaining_amount_minor_units"]
            .as_u64()
            .context("invalid remaining credit")?;
        let total = grant["granted_amount_minor_units"]
            .as_u64()
            .context("invalid grant amount")?;
        ensure!(left <= total, "remaining credit exceeds grant");
        if left == 0 {
            continue;
        }
        let expiry = DateTime::parse_from_rfc3339(
            grant["expires_at"]
                .as_str()
                .context("missing grant expiry")?,
        )?
        .to_utc();
        if expiry.timestamp() > at && next.is_none_or(|(date, _, _)| expiry < date) {
            next = Some((expiry, left, total));
        }
    }
    // Keep Pace's wire format compatible with the other workstation and the
    // stored ledger. The date denotes the start of the UTC expiry day.
    let description = next.map(|(expiry, left, total)| {
        format!(
            "${}.{:02} of ${}.{:02} left · Expires {} (UTC)",
            left / 100,
            left % 100,
            total / 100,
            total % 100,
            expiry.format("%b %-d, %Y")
        )
    });
    Ok(Reading { at, description })
}

fn probe() -> Result<Reading> {
    let key = util::read(home()?.join(".config/opencode/anthropic-console-session"))?;
    let key = key.trim();
    ensure!(
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic() && b != b';'),
        "invalid Claude Console session key"
    );
    let agent = super::super::local_agent();
    let get = |path: &str| -> Result<Value> {
        let mut response = agent
            .get(format!(
                "https://platform.claude.com/api/organizations{path}"
            ))
            .header("Cookie", format!("sessionKey={key}"))
            .header("Accept", "application/json")
            .call()
            .context("read Claude Console (check session and billing access)")?;
        ensure!(
            response.status() == 200,
            "Claude Console returned {}",
            response.status()
        );
        Ok(response.body_mut().read_json()?)
    };
    let organizations = get("")?;
    let mut api = organizations
        .as_array()
        .context("missing Claude organizations")?
        .iter()
        .filter(|org| {
            org["capabilities"]
                .as_array()
                .is_some_and(|caps| caps.iter().any(|c| c == "api"))
        });
    let id = api.next().context("no Claude API organization")?["uuid"]
        .as_str()
        .context("missing Claude organization ID")?;
    ensure!(
        api.next().is_none(),
        "multiple Claude API organizations; cannot identify the grant account"
    );
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid Claude organization ID"
    );
    let at = Utc::now().timestamp();
    promotion(&get(&format!("/{id}/prepaid/credits"))?, at)
}

pub fn balance() -> Result<()> {
    let reading = probe()?;
    let value = match reading.balance()? {
        Some(balance) => serde_json::to_value(balance)?,
        None => json!({"left":0,"total":0}),
    };
    println!("{value}");
    Ok(())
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
    let grant: Value = client.get("grant")?;
    let fresh = grant["checkedAt"]
        .as_i64()
        .is_some_and(|at| (0..270_000).contains(&(Utc::now().timestamp_millis() - at)));
    let reading = if fresh { None } else { Some(probe()?) };
    let shared = client.put("grant", Update { reading })?;
    fs::create_dir_all(&state)?;
    util::store_json(&state.join("shared.json"), &shared)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_unexpired_subscription_grants_count() -> Result<()> {
        let at = 1797514442;
        let grant = |expiry: &str, left: u64| {
            json!({
                "program_id":"subscription_api_credit", "expires_at":expiry,
                "remaining_amount_minor_units":left, "granted_amount_minor_units":20000
            })
        };
        let mut credits = json!({
            "currency":"USD", "balance":{"credits":{"exponent":2}}, "amount":50000,
            "tranches":[grant("2027-01-01T00:00:00Z", 500)],
            "promo_tranches":[grant("2026-01-01T00:00:00Z", 700),
                grant("2027-01-01T00:00:00Z", 0), {"program_id":"unrelated"}]
        });
        assert!(promotion(&credits, at)?.balance()?.is_none());
        credits["promo_tranches"] = json!([
            grant("2027-03-01T00:00:00Z", 5000),
            grant("2027-01-03T00:00:00Z", 107)
        ]);
        let reading = promotion(&credits, at)?;
        let balance = reading.balance()?.unwrap();
        assert_eq!((balance.left, balance.total), (1.07, 200.));
        assert_eq!(balance.expires, 1798934400);
        credits["promo_tranches"][1]["remaining_amount_minor_units"] = json!(20001);
        assert!(promotion(&credits, at).is_err());
        credits["promo_tranches"] = Value::Null;
        assert!(promotion(&credits, at).is_err());
        Ok(())
    }
    #[test]
    fn shared_turns_reserve_a_fixed_amount_and_settle_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let dir = dir.path();
        let t = 1797514442;
        let update = |at| Update {
            reading: Some(Reading {
                at,
                description: Some("$5 of $200 left · Expires Jan 3, 2027 (UTC)".into()),
            }),
        };
        store(dir, update(t), t)?;
        let reserve = |amount| Claim::Reserve {
            id: "a".repeat(32),
            amount,
        };
        let settle = |spent| Claim::Settle {
            id: "a".repeat(32),
            spent,
        };
        assert!(claim(dir, 0, reserve(0.), t).is_err());
        let results = std::thread::scope(|s| {
            let a = s.spawn(|| claim(dir, 0, reserve(4.), t));
            let b = claim(dir, 1, reserve(4.), t);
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
        store(dir, update(later), later)?;
        assert_eq!(summary(dir, later)?.unwrap()["reserved"], 0.);
        assert_eq!(claim(dir, 0, reserve(2.), later)?["reserve"], 2.);
        assert_eq!(claim(dir, 1, reserve(2.), later)?["reserve"], 2.);
        let third = Claim::Reserve {
            id: "b".repeat(32),
            amount: 2.,
        };
        assert!(claim(dir, 1, third, later)?["hold"].is_string());
        assert_eq!(summary(dir, later + 3 * HOUR)?.unwrap()["reserved"], 0.);
        Ok(())
    }

    #[test]
    fn an_older_reading_never_replaces_newer_credit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let at = 1797514442;
        let update = |at, left| Update {
            reading: Some(Reading {
                at,
                description: Some(format!(
                    "${left} of $200.00 left · Expires Jan 3, 2027 (UTC)"
                )),
            }),
        };
        store(dir.path(), update(at, "20.50"), at)?;
        store(dir.path(), update(at - 1, "21.00"), at)?;
        assert_eq!(summary(dir.path(), at)?.unwrap()["left"], 20.5);
        assert!(summary(dir.path(), at + 6 * HOUR)?.is_none());
        assert!(store(dir.path(), update(at + 1, "201"), at).is_err());
        Ok(())
    }

    #[test]
    fn an_empty_grant_stays_visible_until_stale() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let at = 1797514442;
        let reading = Some(Reading {
            at,
            description: None,
        });
        store(dir.path(), Update { reading }, at)?;
        let shown = summary(dir.path(), at)?.unwrap();
        assert_eq!(shown["left"], 0);
        assert!(shown["description"].is_null());
        assert!(summary(dir.path(), at + 6 * HOUR)?.is_none());
        Ok(())
    }
}
