use crate::{agent_tools::home, util};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};

pub mod gateway;
pub mod pace;

// CLIProxy normally renews Claude four hours early and Codex four days
// early. Leave room for retries. Never include a filename, token or account
// identity in output: failure-alert forwards the unit journal by email.
fn renewable(file: &Value, now: i64) -> Result<()> {
    let lead = match file["type"].as_str() {
        Some("claude") => 2 * 3600,
        Some("codex") => 24 * 3600,
        _ => anyhow::bail!("unexpected provider"),
    };
    ensure!(file["disabled"] != true, "disabled");
    for key in ["access_token", "refresh_token"] {
        ensure!(
            file[key].as_str().is_some_and(|s| !s.trim().is_empty()),
            "missing {key}"
        );
    }
    let expires =
        chrono::DateTime::parse_from_rfc3339(file["expired"].as_str().context("missing expiry")?)?
            .timestamp();
    ensure!(expires > now, "access expired");
    ensure!(
        expires - now > lead,
        "renewal overdue (expires in {} min)",
        (expires - now) / 60
    );
    Ok(())
}

pub fn check_logins() -> Result<()> {
    let dir = home()?.join(".cliproxy-rs/auth");
    let now = chrono::Utc::now().timestamp();
    let mut found = [false; 3];
    let names = ["Max", "Ultra", "Codex"];
    let mut issues = vec![];
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let file: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let role = match file["type"].as_str() {
            Some("claude") if path.ends_with("claude-native.json") => 0,
            Some("claude") => 1,
            Some("codex") => 2,
            _ => continue,
        };
        ensure!(!found[role], "duplicate {} login", names[role]);
        found[role] = true;
        if let Err(e) = renewable(&file, now) {
            issues.push(format!("{}: {e}", names[role]));
        }
    }
    for (name, present) in names.into_iter().zip(found) {
        if !present {
            issues.push(format!("{name}: missing login"));
        }
    }
    ensure!(
        issues.is_empty(),
        "Predator subscription renewal: {}",
        issues.join("; ")
    );
    Ok(())
}

#[test]
fn check_renewal_after_normal_retry_window() {
    let mut file = json!({"type":"claude","expired":"2026-12-17T20:00:00Z","refresh_token":"r","access_token":"a"});
    let expiry = chrono::DateTime::parse_from_rfc3339(file["expired"].as_str().unwrap())
        .unwrap()
        .timestamp();
    assert!(renewable(&file, expiry - 3 * 3600).is_ok());
    assert!(renewable(&file, expiry - 3600).is_err());
    file["type"] = json!("codex");
    assert!(renewable(&file, expiry - 12 * 3600).is_err());
    assert!(renewable(&file, expiry - 48 * 3600).is_ok());
    file["refresh_token"] = Value::Null;
    assert!(renewable(&file, expiry - 48 * 3600).is_err());
}

const URL: &str = "http://127.0.0.1:8317";

fn local_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(8)))
        .proxy(None)
        .max_redirects(0)
        .build()
        .into()
}

fn secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn key(keys: &str, prefix: &str) -> Result<String> {
    let value = keys
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .with_context(|| format!("missing {prefix} in CLIProxy keys.env"))?;
    ensure!(valid_key(value), "invalid {prefix} in CLIProxy keys.env");
    Ok(value.to_owned())
}

fn valid_key(value: &str) -> bool {
    value.len() >= 32
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn private_key(path: &Path) -> Result<String> {
    let file = path
        .metadata()
        .with_context(|| format!("read {}", path.display()))?;
    ensure!(
        file.is_file() && file.permissions().mode() & 0o077 == 0,
        "{} must be a private file",
        path.display()
    );
    let key = util::read(path)?.trim().to_owned();
    ensure!(valid_key(&key), "invalid key in {}", path.display());
    Ok(key)
}

fn prepare(dir: &Path) -> Result<String> {
    let auth = dir.join("auth");
    fs::create_dir_all(&auth)?;
    for path in [dir, &auth] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    let keys_path = dir.join("keys.env");
    let config = dir.join("config.yaml");
    if !keys_path.try_exists()? {
        ensure!(
            !config.try_exists()?,
            "refusing to replace existing CLIProxy credentials"
        );
        let keys = format!(
            "CLIPROXY_PORT=8317\nCLIPROXY_CLIENT_KEY=sk-{}\nCLIPROXY_MANAGEMENT_KEY={}\nCLIPROXY_LAPTOP_KEY=sk-{}\n",
            secret()?,
            secret()?,
            secret()?
        );
        util::atomic_write(&keys_path, keys.as_bytes())?;
    }
    let keys = util::read(keys_path)?;
    let client = key(&keys, "CLIPROXY_CLIENT_KEY=")?;
    let management = key(&keys, "CLIPROXY_MANAGEMENT_KEY=")?;
    let laptop = key(&keys, "CLIPROXY_LAPTOP_KEY=")?;
    ensure!(client != laptop, "CLIProxy client keys must be distinct");
    let clients = [client, laptop];
    // CLIProxy hashes the management secret in place. Preserve dashboard edits.
    if !config.try_exists()? {
        let settings = json!({
            "config-version": 8,
            "server": {"host":"127.0.0.1","port":8317},
            "access": {"api-keys":clients},
            "management": {"secret-key":management},
            "oauth": {"auth-dir":auth},
            "routing": {
                "strategy":"soonest-reset", "session-affinity":true,
                "session-affinity-ttl":"1h", "session-affinity-subagents":true,
                "cooldown":{"max-trusted-cooldown":"5h"}
            },
            "observability": {"usage":{"usage-statistics-enabled":true}}
        });
        util::atomic_write(&config, serde_yaml::to_string(&settings)?.as_bytes())?;
    }
    let settings: Value = serde_yaml::from_str(&util::read(&config)?)?;
    ensure!(
        settings["server"]["host"] == "127.0.0.1"
            && settings["server"]["port"] == 8317
            && settings["oauth"]["auth-dir"] == json!(auth)
            && settings["management"]["allow-remote"] != true
            && settings["remote-management"]["allow-remote"] != true
            && settings["access"]["api-keys"] == json!(clients),
        "unexpected CLIProxy server listener, remote management, client keys or credential directory"
    );
    Ok(management)
}

pub fn init() -> Result<()> {
    prepare(&home()?.join(".cliproxy-rs"))?;
    Ok(())
}

const CADDY_UPSTREAMS: &str = "http://localhost:2019/reverse_proxy/upstreams";
const UPSTREAM: &str = "127.0.0.1:8317";
// Leave a slow or long Opus or Codex response time to finish. The unit's
// TimeoutStopSec must stay above this.
const DRAIN: Duration = Duration::from_secs(10 * 60);

/// Runs as CLIProxy's ExecStop. CLIProxy closes its listener without draining,
/// so a stop cuts off any response still streaming. It keeps serving while this
/// waits, so wait for a moment when Caddy has no request in flight to it.
pub fn drain() -> Result<()> {
    let agent = local_agent();
    // An unresponsive CLIProxy is being restarted to recover; holding its
    // requests open would only delay that.
    if let Err(err) = agent.get(format!("{URL}/healthz")).call() {
        eprintln!("cliproxy drain: CLIProxy is not answering, stopping now: {err}");
        return Ok(());
    }
    let start = Instant::now();
    let mut reported = 0;
    loop {
        let active = match agent
            .get(CADDY_UPSTREAMS)
            .call()
            .map_err(anyhow::Error::from)
            .and_then(|mut reply| Ok(reply.body_mut().read_json::<Value>()?))
            .and_then(|upstreams| in_flight(&upstreams))
        {
            Ok(active) => active,
            Err(err) => {
                eprintln!(
                    "cliproxy drain: cannot read Caddy's requests in flight, stopping now: {err:#}"
                );
                return Ok(());
            }
        };
        let waited = start.elapsed().as_secs();
        if active == 0 {
            if reported > 0 {
                eprintln!("cliproxy drain: no requests in flight after {waited}s");
            }
            return Ok(());
        }
        if start.elapsed() >= DRAIN {
            eprintln!(
                "cliproxy drain: stopping with {active} requests still in flight after {waited}s"
            );
            return Ok(());
        }
        if active != reported {
            eprintln!("cliproxy drain: waiting for {active} requests in flight");
            reported = active;
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn in_flight(upstreams: &Value) -> Result<u64> {
    upstreams
        .as_array()
        .context("Caddy upstreams are not a list")?
        .iter()
        .find(|upstream| upstream["address"] == UPSTREAM)
        .with_context(|| format!("Caddy has no upstream {UPSTREAM}"))?["num_requests"]
        .as_u64()
        .context("Caddy upstream has no request count")
}

fn lock_claude(dir: &Path) -> Result<fs::File> {
    let lock = fs::File::create(dir.join("claude-routing.lock"))?;
    lock.lock()?;
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_has_separate_clients_and_refuses_a_public_listener() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let management = prepare(dir.path())?;
        let path = dir.path().join("config.yaml");
        let mut config: Value = serde_yaml::from_str(&util::read(&path)?)?;
        let clients = &config["access"]["api-keys"];
        assert_ne!(clients[0], clients[1]);
        assert_ne!(clients[0], management);
        assert_eq!(prepare(dir.path())?, management);
        config["server"]["host"] = json!("0.0.0.0");
        fs::write(&path, serde_yaml::to_string(&config)?)?;
        assert!(prepare(dir.path()).is_err());
        Ok(())
    }

    #[test]
    fn drain_counts_only_requests_to_cliproxy() -> Result<()> {
        let upstreams = json!([
            {"address": "127.0.0.1:8080", "num_requests": 3, "fails": 0},
            {"address": "127.0.0.1:8317", "num_requests": 2, "fails": 0},
        ]);
        assert_eq!(in_flight(&upstreams)?, 2);
        assert!(in_flight(&json!([{"address": "127.0.0.1:8080", "num_requests": 0}])).is_err());
        Ok(())
    }
}
