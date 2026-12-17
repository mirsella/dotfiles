//! Native Sleev calls bypass Predator. Send only completed ten-minute
//! counters, keyed by the same account digest as the gateway history.
use super::*;
use std::path::Path;

pub(super) type Activity<'a> = [Option<&'a Counts>; 2];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    checked: i64,
    accounts: BTreeMap<String, Counts>,
}

fn logins(home: &Path) -> Result<[Option<String>; 3]> {
    let claude: Value = util::load_json(&home.join(".claude.json"))?;
    let codex: Value = util::load_json(&home.join(".codex/auth.json"))?;
    let opencode: Value = util::load_json(&home.join(".local/share/opencode/auth.json"))?;
    Ok([
        account_digest(&claude["oauthAccount"]["emailAddress"]),
        account_digest(&codex["tokens"]["account_id"]).filter(|_| codex["auth_mode"] == "chatgpt"),
        account_digest(&opencode["openai"]["accountId"])
            .filter(|_| opencode["openai"]["type"] == "oauth"),
    ])
}

// Sleev records the harness, not a per-request account. On a login change
// discard ambiguous buckets instead of relabelling a week of the old login.
type Binding = (Option<String>, i64);

fn collect(
    db: &Path,
    logins: [Option<String>; 3],
    bindings: &mut Option<[Binding; 3]>,
    now: i64,
) -> Result<Update> {
    let end = now / BIN * BIN;
    let start = end - 7 * DAY;
    let sources = bindings.get_or_insert_with(|| logins.clone().map(|id| (id, start)));
    let mut accounts = BTreeMap::<String, Counts>::new();
    for (binding, id) in sources.iter_mut().zip(logins) {
        if binding.0 != id {
            *binding = (id, end + BIN);
        }
        if let Some(key) = &binding.0 {
            accounts.entry(key.clone()).or_default();
        }
    }
    // `custom` is the relay. Never add those requests a second time.
    let sql = format!(
        "SELECT CASE
           WHEN provider='anthropic' AND harness IN ('opencode','claude-code') THEN 0
           WHEN provider IN ('openai','codex') AND harness IN ('chatgpt','codex cli') THEN 1
           WHEN provider IN ('openai','codex') AND harness='opencode' THEN 2
         END AS source, unixepoch(completed_at)/{BIN}*{BIN} AS at, count(*) AS n
         FROM tracking WHERE received_at >= datetime({start},'unixepoch')
         AND completed_at < datetime({end},'unixepoch') AND source IS NOT NULL
          AND (total_output>0 OR total_reasoning>0)
         AND json_extract(upstream_calls_json,'$[#-1].error_category') IS NULL
         GROUP BY 1,2"
    );
    #[derive(Deserialize)]
    struct Bucket {
        source: usize,
        at: i64,
        n: u32,
    }
    let rows = util::output("sqlite3", &["-readonly", "-json", util::path(db)?, &sql])?;
    if !rows.trim().is_empty() {
        for row in serde_json::from_str::<Vec<Bucket>>(&rows)? {
            let (id, since) = &sources[row.source];
            if let Some(id) = id
                && row.at >= *since
            {
                *accounts.get_mut(id).unwrap().entry(row.at).or_default() += row.n;
            }
        }
    }
    Ok(Update {
        checked: now,
        accounts,
    })
}

pub(in crate::cliproxy) fn sync(dir: &Path) -> Result<()> {
    let home = home()?;
    let state = dir.join("pace-logins.json");
    let mut bindings = util::load_json(&state)?;
    let update = collect(
        &home.join(".local/share/sleev/sleeve.sqlite"),
        logins(&home)?,
        &mut bindings,
        Utc::now().timestamp(),
    )?;
    util::store_json(&state, &bindings)?;
    if let Some(client) = api::Client::configured(dir)? {
        client.put("direct", update)?;
    }
    Ok(())
}

pub(super) fn store(dir: &Path, device: usize, update: Update, now: i64) -> Result<Value> {
    let end = update.checked / BIN * BIN;
    ensure!(
        (now - 300..=now + 60).contains(&update.checked) && update.accounts.len() <= 3,
        "invalid Sleev snapshot"
    );
    for (key, bins) in &update.accounts {
        ensure!(
            key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid login digest"
        );
        ensure!(
            bins.iter().all(|(&t, &n)| t % BIN == 0
                && (end - 7 * DAY..end).contains(&t)
                && (1..=100_000).contains(&n)),
            "invalid Sleev counter"
        );
    }
    // Full snapshots replace rather than add, including after offline periods.
    let path = dir.join(format!("pace-direct-{device}.json"));
    let lock = std::fs::File::create(dir.join("pace-direct.lock"))?;
    lock.lock()?;
    let old: Option<Update> = util::load_json(&path)?;
    ensure!(
        old.is_none_or(|u| u.checked <= update.checked),
        "out-of-order Sleev snapshot"
    );
    util::store_json(&path, &update)?;
    Ok(json!({"checked":update.checked}))
}

pub(super) fn load(dir: &Path, now: i64) -> [Option<Update>; 2] {
    std::array::from_fn(|device| {
        let path = dir.join(format!("pace-direct-{device}.json"));
        let saved: Option<Update> = util::load_json(&path).unwrap_or_else(|e| {
            eprintln!("Pace: omitting unreadable Sleev counters: {e:#}");
            None
        });
        saved.filter(|u| (now - 7 * DAY..=now + 60).contains(&u.checked))
    })
}

pub(super) fn activity<'a>(devices: &'a [Option<Update>; 2], key: &str) -> Activity<'a> {
    devices
        .each_ref()
        .map(|d| d.as_ref()?.accounts.get(account_id(key)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_native_output_once_and_never_relabels_an_old_login() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("sleev.sqlite");
        let now = 10 * DAY;
        let t = now - BIN;
        let sql = format!("CREATE TABLE tracking(provider,harness,received_at,completed_at,total_output,total_reasoning,upstream_calls_json);
            INSERT INTO tracking SELECT provider, 'opencode', datetime({t},'unixepoch'),
              datetime({t}+delay,'unixepoch'), tokens, 0, calls FROM (
                SELECT 'openai' provider, 0 delay, 1 tokens, '[]' calls
                UNION ALL SELECT 'codex',0,1,'[]'
                UNION ALL SELECT 'custom',0,1,'[]'
                UNION ALL SELECT 'openai',0,0,'[]'
                UNION ALL SELECT 'openai',600,1,'[]'
                UNION ALL SELECT 'openai',0,1,'[{{\"error_category\":\"failed\"}}]');");
        util::output("sqlite3", &[util::path(&db)?, &sql])?;
        let mut bindings = None;
        let id = "a".repeat(64);
        let key = format!("0:{id}");
        for device in [0, 0, 1] {
            let update = collect(&db, [None, None, Some(id.clone())], &mut bindings, now)?;
            store(dir.path(), device, update, now)?;
        }
        let data = load(dir.path(), now);
        let expected = Counts::from([(t, 2)]);
        assert_eq!(activity(&data, &key), [Some(&expected); 2]);
        assert_eq!(activity(&data, "1:unknown"), [None, None]);
        let new_id = "b".repeat(64);
        let switched = collect(
            &db,
            [None, None, Some(new_id.clone())],
            &mut bindings,
            now + BIN,
        )?;
        assert!(switched.accounts[&new_id].is_empty());
        assert!(!switched.accounts.contains_key(&id));
        Ok(())
    }
}
