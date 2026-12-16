use crate::{agent_tools::home, t3_settings, util};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

pub mod gateway;
pub mod pace;
mod preference;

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

fn prepare(dir: &Path, server: bool) -> Result<String> {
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
        let mut keys = format!(
            "CLIPROXY_PORT=8317\nCLIPROXY_CLIENT_KEY=sk-{}\nCLIPROXY_MANAGEMENT_KEY={}\n",
            secret()?,
            secret()?
        );
        if server {
            keys.push_str(&format!("CLIPROXY_LAPTOP_KEY=sk-{}\n", secret()?));
        }
        util::atomic_write(&keys_path, keys.as_bytes())?;
    }
    let keys = util::read(keys_path)?;
    let client = key(&keys, "CLIPROXY_CLIENT_KEY=")?;
    let management = key(&keys, "CLIPROXY_MANAGEMENT_KEY=")?;
    let mut clients = vec![client.clone()];
    if server {
        let laptop = key(&keys, "CLIPROXY_LAPTOP_KEY=")?;
        ensure!(client != laptop, "CLIProxy client keys must be distinct");
        clients.push(laptop);
    }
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
    if server {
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
    } else {
        util::atomic_write(&dir.join("client-key"), client.as_bytes())?;
    }
    Ok(management)
}

pub fn init(server: bool) -> Result<()> {
    let home = home()?;
    let key = prepare(&home.join(".cliproxy-rs"), server)?;
    if server {
        return Ok(());
    }
    // An unrelated T3 settings conflict must not take the gateway offline.
    if let Err(e) =
        t3_settings::configure_cliproxy(&t3_settings::resolve_base_dir(&home, None), URL, &key)
    {
        eprintln!("CLIProxy: failed to configure T3 usage: {e:#}");
    }
    Ok(())
}

fn native_login(home: &Path) -> Result<Value> {
    let mut credentials: Value = util::load_json(&home.join(".claude/.credentials.json"))?;
    let login = credentials
        .get_mut("claudeAiOauth")
        .context("Claude Code is not signed in")?
        .take();
    for field in ["accountUuid", "organizationUuid", "accessToken"] {
        ensure!(
            login[field].as_str().is_some_and(|s| !s.is_empty()),
            "missing Claude Code {field}"
        );
    }
    Ok(login)
}

fn expiry(login: &Value) -> Result<DateTime<Utc>> {
    login["expiresAt"]
        .as_i64()
        .and_then(DateTime::from_timestamp_millis)
        .context("invalid Claude Code expiry")
}

fn update_native(file: &mut Value, login: &Value) -> Result<()> {
    ensure!(
        file["type"] == "claude"
            && file["account_uuid"] == login["accountUuid"]
            && file["organization_uuid"] == login["organizationUuid"],
        "Claude Code account changed; unlink the old CLIProxy credential before linking another"
    );
    ensure!(
        file.get("refresh_token").is_none(),
        "refusing to overwrite an independent CLIProxy login"
    );
    let expires = expiry(login)?;
    ensure!(expires > Utc::now(), "Claude Code access token has expired");
    file["expired"] = json!(expires.to_rfc3339());
    file["access_token"] = login["accessToken"].clone();
    Ok(())
}

// The timer and interactive Pace changes both write the native credential.
fn lock_claude(dir: &Path) -> Result<fs::File> {
    let lock = fs::File::create(dir.join("claude-routing.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub fn sync_claude(link: Option<String>) -> Result<()> {
    let home = home()?;
    let dir = home.join(".cliproxy-rs");
    let _lock = lock_claude(&dir)?;
    let path = dir.join("auth/claude-native.json");
    let mut login = native_login(&home)?;
    let previous: Value = util::load_json(&path)?;
    let mut file = if let Some(alias) = link {
        ensure!(!path.try_exists()?, "Claude Code already linked");
        let state: Value = util::load_json(&home.join(".claude.json"))?;
        let account = &state["oauthAccount"];
        ensure!(
            account["accountUuid"] == login["accountUuid"] && account["emailAddress"].is_string(),
            "Claude Code account metadata does not match the login"
        );
        // End this turn but release its binding for a manual resend.
        // Weekly caps still fail over within the original request.
        json!({"type":"claude","email":account["emailAddress"],"note":alias,
        "account_uuid":login["accountUuid"],"organization_uuid":login["organizationUuid"],
        "request_scoped_errors":[{
            "status":429, "action":"stop-and-cooldown",
            "match-regexr":[r"(?i)\b(5[ -]?h(our)?s?|five[ -]?hours?|session)[ -]+(usage[ -]+)?limit\b"]
        }]})
    } else {
        previous.clone()
    };
    if file["disabled"] == true {
        return Ok(());
    }
    if expiry(&login)? <= Utc::now() + chrono::Duration::minutes(4) {
        // Claude Code owns token rotation and its lock. Empty SDK input runs its
        // startup refresh without a prompt, hooks, MCPs or the gateway settings.
        let status = Command::new(home.join(".local/bin/claude"))
            .current_dir(&dir)
            .args([
                "-p",
                "--setting-sources",
                "",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--disable-slash-commands",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ])
            .env_clear()
            .env("HOME", &home)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()?;
        ensure!(status.success(), "Claude Code refresh failed: {status}");
        let refreshed = native_login(&home)?;
        ensure!(
            expiry(&refreshed)? > expiry(&login)?,
            "Claude Code did not renew its access token"
        );
        login = refreshed;
    }
    update_native(&mut file, &login)?;
    save_mirror(&path, &previous, &file)
}

fn save_mirror(path: &Path, previous: &Value, file: &Value) -> Result<()> {
    if file != previous {
        ensure!(
            util::load_json::<Value>(path)? == *previous,
            "CLIProxy credential changed during sync"
        );
        util::store_json(path, file)?;
    }
    Ok(())
}

// Decode metadata only from the native login, never use it to authenticate a client.
fn claims(token: &Value) -> Result<Value> {
    let payload = token
        .as_str()
        .and_then(|s| s.split('.').nth(1))
        .context("missing Codex JWT payload")?;
    Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?)
}

fn codex_mirror(auth: &Value, file: &mut Value) -> Result<DateTime<Utc>> {
    let tokens = &auth["tokens"];
    let account = &tokens["account_id"];
    let access = claims(&tokens["access_token"])?;
    let identity = claims(&tokens["id_token"])?;
    let namespace = "https://api.openai.com/auth";
    ensure!(
        auth["auth_mode"] == "chatgpt"
            && account.as_str().is_some_and(|id| !id.is_empty())
            && access[namespace]["chatgpt_account_id"] == *account
            && identity[namespace]["chatgpt_account_id"] == *account
            && identity["email"].is_string(),
        "invalid Codex ChatGPT account metadata"
    );
    ensure!(
        file["type"] == "codex"
            && file.get("refresh_token").is_none()
            && file["account_id"] == *account
            && file["email"] == identity["email"],
        "refusing to replace another CLIProxy login; check the linked Codex account"
    );
    let expires = access["exp"]
        .as_i64()
        .and_then(|s| DateTime::from_timestamp(s, 0))
        .context("invalid Codex expiry")?;
    file["access_token"] = tokens["access_token"].clone();
    file["id_token"] = tokens["id_token"].clone();
    file["expired"] = json!(expires.to_rfc3339());
    Ok(expires)
}

fn refresh_codex(home: &Path) -> Result<()> {
    // Keep the native OAuth lock and rotation in Codex. Override the active
    // inference provider so account/read sees the ChatGPT login.
    let mut child = Command::new(home.join(".local/bin/codex"))
        .current_dir(home.join(".cliproxy-rs"))
        .env("CODEX_HOME", home.join(".codex"))
        .args(["app-server", "-c", "model_provider=\"openai\""])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| -> Result<()> {
        let mut input = child.stdin.take().context("missing Codex stdin")?;
        let mut lines =
            BufReader::new(child.stdout.take().context("missing Codex stdout")?).lines();
        for request in [
            json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"cliproxy_sync","version":"1"}}}),
            json!({"method":"initialized","params":{}}),
            json!({"id":2,"method":"account/read","params":{"refreshToken":true}}),
        ] {
            writeln!(input, "{request}")?;
            if let Some(id) = request.get("id") {
                loop {
                    let line = lines.next().context("Codex closed its account stream")??;
                    let response: Value = serde_json::from_str(&line)?;
                    if response["id"] == *id {
                        ensure!(
                            response["result"].is_object(),
                            "Codex {} failed",
                            request["method"]
                        );
                        break;
                    }
                }
            }
        }
        Ok(())
    })();
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "Codex refresh failed: {status}");
    Ok(())
}

pub fn sync_codex(link: bool) -> Result<()> {
    let home = home()?;
    let path = home.join(".cliproxy-rs/auth/codex-native.json");
    let native = home.join(".codex/auth.json");
    let previous: Value = util::load_json(&path)?;
    ensure!(!link || !path.try_exists()?, "Codex already linked");
    if previous["disabled"] == true {
        return Ok(());
    }
    let auth: Value = util::load_json(&native)?;
    let mut file = if link {
        json!({"type":"codex","note":"ChatGPT","account_id":auth["tokens"]["account_id"],
            "email":claims(&auth["tokens"]["id_token"])?["email"]})
    } else {
        previous.clone()
    };
    let renew_by = Utc::now() + chrono::Duration::hours(12);
    if codex_mirror(&auth, &mut file)? <= renew_by {
        refresh_codex(&home)?;
        ensure!(
            codex_mirror(&util::load_json(&native)?, &mut file)? > renew_by,
            "Codex did not renew its access token"
        );
    }
    save_mirror(&path, &previous, &file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_mirror_preserves_native_ownership_and_validates_both_tokens() -> Result<()> {
        let token = |id: &str| {
            let claims = json!({"exp":4102444800i64,"email":"a@example.com","https://api.openai.com/auth":{"chatgpt_account_id":id}});
            format!("header.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()))
        };
        let mut auth = json!({"auth_mode":"chatgpt","tokens":{"account_id":"a","access_token":token("a"),
            "id_token":token("a"),"refresh_token":"private"}});
        let mut file =
            json!({"type":"codex","account_id":"a","email":"a@example.com","note":"work"});
        codex_mirror(&auth, &mut file)?;
        assert_eq!(file["note"], "work");
        assert_eq!(file["expired"], "2100-01-01T00:00:00+00:00");
        assert!(!file.to_string().contains("private"));
        for field in ["id_token", "access_token"] {
            auth["tokens"][field] = json!(token("b"));
            assert!(codex_mirror(&auth, &mut file).is_err());
            auth["tokens"][field] = json!(token("a"));
        }
        file["refresh_token"] = json!("existing");
        assert!(codex_mirror(&auth, &mut file).is_err());
        Ok(())
    }

    #[test]
    fn mirror_does_not_transfer_refresh_ownership_or_switch_accounts() -> Result<()> {
        let mut file =
            json!({"type":"claude","account_uuid":"a","organization_uuid":"o","note":"work"});
        let mut login = json!({"accountUuid":"a","organizationUuid":"o","accessToken":"new",
            "refreshToken":"private","expiresAt":4102444800000i64});
        update_native(&mut file, &login)?;
        assert_eq!(file["access_token"], "new");
        assert_eq!(file["note"], "work");
        assert!(!file.to_string().contains("private"));
        login["accountUuid"] = json!("b");
        assert!(update_native(&mut file, &login).is_err());
        Ok(())
    }

    #[test]
    fn restart_preserves_account_keys_and_dashboard_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = prepare(dir.path(), false)?;
        let config = dir.path().join("config.yaml");
        fs::write(&config, "edited")?;
        assert_eq!(prepare(dir.path(), false)?, key);
        assert_eq!(util::read(config)?, "edited");
        fs::remove_file(dir.path().join("keys.env"))?;
        assert!(prepare(dir.path(), false).is_err());
        Ok(())
    }

    #[test]
    fn server_has_separate_clients_and_refuses_a_public_listener() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let management = prepare(dir.path(), true)?;
        let path = dir.path().join("config.yaml");
        let mut config: Value = serde_yaml::from_str(&util::read(&path)?)?;
        let clients = &config["access"]["api-keys"];
        assert_ne!(clients[0], clients[1]);
        assert_ne!(clients[0], management);
        assert_eq!(prepare(dir.path(), true)?, management);
        config["server"]["host"] = json!("0.0.0.0");
        fs::write(&path, serde_yaml::to_string(&config)?)?;
        assert!(prepare(dir.path(), true).is_err());
        Ok(())
    }
}
