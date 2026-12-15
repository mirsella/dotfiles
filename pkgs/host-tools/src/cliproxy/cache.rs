//! CLIProxy records can include client keys and response headers. Deserialize
//! only the fields needed for aggregate cache statistics; never save raw events.
use super::{URL, home, key, local_agent, util};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

const DAY: i64 = 86400;
const BUCKET: i64 = 300;

#[derive(Deserialize)]
struct Event {
    provider: String,
    timestamp: String,
    failed: bool,
    tokens: Tokens,
}

#[derive(Deserialize)]
struct Tokens {
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cache_creation_5m_tokens: Option<u64>,
    cache_creation_1h_tokens: Option<u64>,
}

#[derive(Default, Deserialize, Serialize)]
struct Totals {
    requests: u64,
    input: u64,
    read: u64,
    five: u64,
    hour: u64,
    unknown: u64,
}

impl Totals {
    fn add(&mut self, t: &Tokens) {
        let total = t.input_tokens + t.cache_read_tokens + t.cache_creation_tokens;
        if total == 0 {
            return;
        }
        self.requests += 1;
        self.input += total;
        self.read += t.cache_read_tokens;
        let five = t.cache_creation_5m_tokens.unwrap_or(0);
        let hour = t.cache_creation_1h_tokens.unwrap_or(0);
        if five + hour > t.cache_creation_tokens {
            eprintln!("Pace: inconsistent Claude cache buckets; recording unclassified writes");
            self.unknown += t.cache_creation_tokens;
            return;
        }
        self.five += five;
        self.hour += hour;
        self.unknown += t.cache_creation_tokens - five - hour;
    }
}

#[derive(Default, Deserialize, Serialize)]
struct History {
    checked: i64,
    buckets: BTreeMap<i64, Totals>,
}

pub fn collect() -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let lock = std::fs::File::create(dir.join("pace-cache.lock"))?;
    lock.lock()?;
    let path = dir.join("pace-cache.json");
    let mut history: History = util::load_json(&path)?;
    let keys = util::read(dir.join("keys.env"))?;
    let key = key(&keys, "CLIPROXY_MANAGEMENT_KEY=")?;
    let now = Utc::now().timestamp();
    let agent = local_agent();
    // CLIProxy's queue has a 60s expiry. Bound each read and let the next
    // timer handle any backlog, even if requests are still arriving.
    for _ in 0..10 {
        let events: Vec<Event> = agent
            .get(format!(
                "{URL}/v8/management/observability/usage/queue?count=100"
            ))
            .header("Authorization", format!("Bearer {key}"))
            .call()?
            .body_mut()
            .read_json()?;
        let full = events.len() == 100;
        for event in events {
            if event.provider != "claude" || event.failed {
                continue;
            }
            let at = DateTime::parse_from_rfc3339(&event.timestamp)?.timestamp();
            if (0..DAY).contains(&(now - at)) {
                history
                    .buckets
                    .entry(at / BUCKET * BUCKET)
                    .or_default()
                    .add(&event.tokens);
            }
        }
        if !full {
            break;
        }
    }
    history.checked = now;
    history.buckets.retain(|at, _| *at > now - DAY);
    util::store_json(&path, &history)
}

pub(super) fn summary(dir: &Path, now: i64) -> Result<Value> {
    let history: History = util::load_json(&dir.join("pace-cache.json"))?;
    if !(0..150).contains(&(now - history.checked)) {
        return Ok(Value::Null);
    }
    let mut total = Totals::default();
    for (at, t) in history.buckets {
        if !(0..DAY).contains(&(now - at)) {
            continue;
        }
        total.requests += t.requests;
        total.input += t.input;
        total.read += t.read;
        total.five += t.five;
        total.hour += t.hour;
        total.unknown += t.unknown;
    }
    Ok(json!(total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_reads_include_writes_in_denominator_and_unknown_ttls_stay_unknown() {
        let mut totals = Totals::default();
        let mut tokens = Tokens {
            input_tokens: 10,
            cache_read_tokens: 80,
            cache_creation_tokens: 10,
            cache_creation_5m_tokens: Some(3),
            cache_creation_1h_tokens: Some(7),
        };
        totals.add(&tokens);
        tokens.cache_creation_1h_tokens = None;
        totals.add(&tokens);
        assert_eq!((totals.read, totals.input), (160, 200));
        assert_eq!((totals.five, totals.hour, totals.unknown), (6, 7, 7));
    }
}
