//! Only Predator traffic uses the relay. Native clients authenticate directly
//! with their providers, so switching also changes the clients' settings.
use super::{home, local_agent, pace, private_key, util};
use anyhow::{Context, Result, bail, ensure};
use async_compression::{Level, tokio::bufread::ZstdEncoder};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio_util::io::{ReaderStream, StreamReader};

const REMOTE: &str = "https://mirsella.mooo.com/inference";
const LISTEN: &str = "127.0.0.1:18317";

mod failover;

#[derive(Default, clap::Subcommand)]
pub enum Action {
    /// Show the active route, Predator limits and native login status.
    ///
    /// Tests the relay, authenticated model catalog and Pace meters.
    /// If Predator's catalog cannot be verified over HTTPS, also check its
    /// listener over SSH. Local mode doesn't require Predator or the relay.
    #[default]
    Status,
    /// Sign in with the official client without changing the route.
    #[command(subcommand)]
    Login(Login),
    /// Connect T3's usage display to Predator's read-only quota feed.
    T3,
    /// Use each client's own provider login through Sleev, without CLIProxy.
    ///
    /// Reopen Claude Code, Codex and OpenCode. Sign in if needed using
    /// claude auth login --claudeai, codex login or opencode auth login.
    Local,
    /// Switch to Predator after checking its models and Pace meters.
    ///
    /// Requires predator-key and pace-api-key in ~/.cliproxy-rs.
    /// A failed check leaves the current selection in place.
    Predator,
    /// Print the current Pace report as JSON.
    Pace,
    /// Share direct subscription request counts from this workstation.
    Direct,
    /// Set how Predator assigns new Claude chats.
    Route {
        #[arg(value_enum)]
        mode: pace::Routing,
    },
    /// Print Claude's linked five-hour reset as Unix seconds.
    ClaudeReset,
    /// Synchronize the promotional balance with Predator, or reserve or settle a turn.
    Grant {
        #[command(subcommand)]
        action: Option<pace::grant::Claim>,
    },
    /// Replay routing and inspect forecast accuracy on Predator.
    Insights {
        /// Anonymized [unix time, session number, body bytes, cache reads] rows.
        #[arg(long)]
        calls: Option<PathBuf>,
    },
    /// Run Predator's system services.
    #[command(subcommand, hide = true)]
    Server(Server),
    #[command(hide = true)]
    Serve,
    #[command(hide = true)]
    Watch,
}

#[derive(clap::Subcommand)]
pub enum Server {
    Init,
    Drain,
    CheckLogins,
    Api,
    Collect,
    Hermes,
}

#[derive(Clone, Copy, clap::Subcommand)]
pub enum Login {
    /// Choose a Claude subscription in the browser.
    Claude,
    /// Sign in to Codex with ChatGPT.
    Codex,
}

impl Login {
    fn wrapper(self) -> Result<PathBuf> {
        Ok(home()?.join(".nix-profile/bin").join(match self {
            Self::Claude => "claude-direct",
            Self::Codex => "codex-direct",
        }))
    }

    fn login(self) -> Result<()> {
        use std::os::unix::process::CommandExt;
        let args: &[&str] = match self {
            Self::Claude => &["auth", "login", "--claudeai"],
            Self::Codex => &["login"],
        };
        Err(Command::new(self.wrapper()?).args(args).exec()).context("launch native login")
    }

    fn status(self) -> Result<Option<&'static str>> {
        let mut cmd = Command::new("/usr/bin/timeout");
        cmd.arg("8s").arg(self.wrapper()?);
        match self {
            Self::Claude => {
                let out = cmd.args(["auth", "status"]).output()?;
                let auth: Value =
                    serde_json::from_slice(&out.stdout).context("Claude auth status")?;
                if auth["loggedIn"] == false {
                    return Ok(None);
                }
                ensure!(
                    out.status.success() && auth["loggedIn"] == true,
                    "Claude auth status failed"
                );
                Ok(Some(match auth["planTier"].as_str() {
                    Some("max_20x") => "Ultra (20×)",
                    Some("max_5x") => "Max (5×)",
                    _ => "signed in",
                }))
            }
            Self::Codex => {
                let out = cmd.args(["login", "status"]).output()?;
                if out.status.success() {
                    return Ok(Some("signed in"));
                }
                ensure!(
                    [out.stderr, out.stdout]
                        .iter()
                        .any(|b| String::from_utf8_lossy(b).trim() == "Not logged in"),
                    "Codex login status failed: {}",
                    out.status
                );
                Ok(None)
            }
        }
    }
}

pub(super) fn central(dir: &Path) -> Result<bool> {
    let path = dir.join("gateway.json");
    if !path.try_exists()? {
        return Ok(false);
    }
    ensure!(
        util::load_json::<Value>(&path)? == json!({"predator":true}),
        "invalid gateway.json: local mode requires no selection file"
    );
    Ok(true)
}

fn selector(agent: &ureq::Agent) -> Result<()> {
    let response = agent
        .get(format!("http://{LISTEN}/healthz"))
        .call()
        .context("selector unavailable")?;
    ensure!(
        response.status() == StatusCode::NO_CONTENT,
        "unexpected selector response: {}",
        response.status()
    );
    Ok(())
}

fn catalog(agent: &ureq::Agent, endpoint: &str, key: &str) -> Result<usize> {
    let mut response = agent
        .get(format!("{endpoint}/v1/models"))
        .header("Authorization", format!("Bearer {key}"))
        .call()
        .context("model request failed")?;
    ensure!(
        response.status() == StatusCode::OK,
        "unexpected catalog response: {}",
        response.status()
    );
    let models: Value = response.body_mut().read_json()?;
    let models = models["data"]
        .as_array()
        .filter(|m| !m.is_empty())
        .context("empty model catalog")?;
    for (provider, owner) in [("claude", "anthropic"), ("codex", "openai")] {
        ensure!(
            models.iter().any(|m| m["owned_by"] == owner),
            "no {provider} models"
        );
    }
    Ok(models.len())
}

fn meters(dir: &Path, agent: &ureq::Agent) -> Result<(i64, Value)> {
    ensure!(
        dir.join("pace-api-key").try_exists()?,
        "missing pace-api-key"
    );
    let report = pace::api::Client::predator(dir, agent.clone())?.report()?;
    let now = chrono::Utc::now().timestamp();
    pace::check_remote_accounts(&report, now)?;
    let checked = report["checked"]
        .as_i64()
        .context("missing report timestamp")?;
    let age = now.saturating_sub(checked);
    ensure!((0..360).contains(&age), "invalid report age ({age}s)");
    Ok((age, report))
}

// Caddy can answer even when CLIProxy is down. Without a key the HTTPS
// response only proves reachability, never that this route is usable.
fn predator_catalog(dir: &Path, agent: &ureq::Agent, endpoint: &str) -> Result<usize> {
    let path = dir.join("predator-key");
    if path.try_exists()? {
        return catalog(agent, endpoint, &private_key(&path)?);
    }
    let response = agent
        .get(format!("{endpoint}/v1/models"))
        .config()
        .http_status_as_error(false)
        .build()
        .call()
        .context("HTTPS unreachable; missing predator-key")?;
    bail!(
        "HTTPS reachable (HTTP {}); missing predator-key",
        response.status().as_u16()
    )
}

fn predator_listener() -> Result<()> {
    let code = util::output(
        "/usr/bin/timeout",
        &[
            "6s",
            "/usr/bin/ssh",
            "-nT",
            "-oBatchMode=yes",
            "-oConnectTimeout=3",
            "-oStrictHostKeyChecking=yes",
            "predator",
            "curl --noproxy '*' -sS --max-time 2 -o /dev/null -w '%{http_code}' http://127.0.0.1:8317/healthz",
        ],
    )?;
    ensure!(code == "200", "health check returned HTTP {code}");
    Ok(())
}

fn show_predator(models: Result<usize>, pace: Result<(i64, Value)>) -> bool {
    let ready = models.is_ok() && pace.is_ok();
    println!("\nPredator: {}", if ready { "ready" } else { "not ready" });
    match models {
        Ok(n) => println!("  Catalog: healthy ({n} models, authenticated)"),
        Err(e) => println!("  Catalog: {e:#}"),
    }
    match pace {
        Ok((age, report)) => {
            println!(
                "  Pace:    {} ({age}s old)",
                report["routing"].as_str().unwrap_or("unknown mode")
            );
            for row in report["accounts"].as_array().unwrap() {
                let name = row["plan"].as_str().unwrap_or("Unknown");
                let Some(used) = row["limits"]["weekly"]["used"].as_f64() else {
                    continue;
                };
                let limit = if used >= 100. {
                    "weekly limit".to_owned()
                } else if row["limits"]["session"]["used"]
                    .as_f64()
                    .is_some_and(|v| v >= 100.)
                    && row["limits"]["session"]["reset"]
                        .as_i64()
                        .is_some_and(|r| r > chrono::Utc::now().timestamp())
                {
                    "5h limit".to_owned()
                } else {
                    format!("{:.1}% left this week", 100. - used)
                };
                println!("  {name:9} {limit}");
                let active = &row["activeSessions"];
                if let Some(n) = active["count"].as_u64() {
                    let rate = active["hourly"]
                        .as_f64()
                        .map(|r| format!("{r:.2} weekly points/h"))
                        .unwrap_or_else(|| "learning rate".into());
                    println!("    Active sessions: {n} · {rate}");
                }
                if name == "Max" {
                    let capacity = row["capacity"]
                        .as_f64()
                        .map(|v| format!("{:.1}% measured", v * 100.))
                        .unwrap_or_else(|| match row["calibrationHours"].as_u64() {
                            Some(n) if n < 8 => format!("50% estimated ({n}/8 matched hours)"),
                            _ => "50% estimated".into(),
                        });
                    let cost = row["sessionCost"]
                        .as_f64()
                        .map(|v| format!("{v:.1}× measured"))
                        .unwrap_or_else(|| "learning".into());
                    println!("    Capacity vs Ultra: {capacity} · 5h cost: {cost}");
                }
            }
            if report["grant"].is_object() {
                let balance = report["grant"]["description"]
                    .as_str()
                    .unwrap_or("$0 · No active grant");
                println!("  API grant {balance}");
                let grant = &report["grant"];
                if let Some(target) = grant["dailyTarget"].as_f64() {
                    let risk = grant["unused"]
                        .as_f64()
                        .map(|v| format!("${v:.2} projected unused"))
                        .unwrap_or_else(|| "learning spend rate".into());
                    println!(
                        "    ${:.2} reserved · ${target:.2}/day to use it · {risk}",
                        grant["reserved"].as_f64().unwrap_or_default()
                    );
                }
            }
        }
        Err(e) => println!("  Pace:    {e:#}"),
    }
    ready
}

fn status(dir: &Path, agent: &ureq::Agent) -> Result<()> {
    let selected = central(dir);
    match &selected {
        Ok(true) => println!("Selected: Predator"),
        Ok(false) => println!("Selected: local (native provider logins, no CLIProxy)"),
        Err(e) => println!("Selected: unknown ({e:#})"),
    }
    let key = private_key(&dir.join("client-key"));
    let selector = selector(agent);
    match (&selector, &key) {
        (Ok(()), Ok(_)) => println!("Selector: healthy ({LISTEN})"),
        (Err(e), _) | (_, Err(e)) => println!("Selector: {e:#}"),
    }
    let usable = selector.is_ok() && key.is_ok();

    // Probe independently so an outage on one path doesn't hide the other.
    let remote = std::thread::scope(|s| {
        let claude = s.spawn(|| Login::Claude.status());
        let codex = s.spawn(|| Login::Codex.status());
        let models = s.spawn(|| {
            let models = predator_catalog(dir, agent, REMOTE);
            let listener = models.is_err().then(predator_listener);
            (models, listener)
        });
        let pace = meters(dir, agent);
        let (models, listener) = models.join().unwrap();
        let remote = show_predator(models, pace);
        if let Some(result) = listener {
            match result {
                Ok(()) => println!("  CLIProxy: healthy (/healthz via SSH)"),
                Err(e) => println!("  CLIProxy: SSH health check failed: {e:#}"),
            }
        }
        println!("\nLocal logins:");
        for (name, check) in [("Claude", claude), ("Codex", codex)] {
            match check.join().unwrap() {
                Ok(state) => println!("  {name:9} {}", state.unwrap_or("signed out")),
                Err(e) => println!("  {name:9} unknown ({e:#})"),
            }
        }
        remote
    });
    ensure!(
        !selected? || (usable && remote),
        "selected CLIProxy path is not ready"
    );
    Ok(())
}

// Render only the three managed clients. A full `chezmoi apply` also runs
// unrelated hooks. Never overwrite local edits or leave half a switch behind.
fn switch_locked(dir: &Path, remote: bool) -> Result<()> {
    let previous = central(dir)?;
    if previous == remote {
        return Ok(());
    }
    let home = dir.parent().context("missing home")?;
    let render =
        |path: &Path| util::command_output(Command::new("/usr/bin/chezmoi").arg("cat").arg(path));
    let mut clients = Vec::new();
    for name in [
        ".claude/settings.json",
        ".codex/config.toml",
        ".config/opencode/opencode.jsonc",
    ] {
        let path = home.join(name);
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected a regular file: {name}"
        );
        let old = fs::read(&path)?;
        ensure!(
            old == render(&path)?,
            "{name} has unapplied changes; reconcile with chezmoi first"
        );
        clients.push((path, old));
    }
    let marker = dir.join("gateway.json");
    let select = |predator| -> Result<()> {
        if predator {
            util::store_json(&marker, &json!({"predator":true}))
        } else {
            Ok(fs::remove_file(&marker)?)
        }
    };
    select(remote)?;
    let mut written = 0;
    let mut apply = || -> Result<()> {
        for (path, old) in &clients {
            let new = render(path)?;
            let settings = std::str::from_utf8(&new)?;
            ensure!(
                settings.contains(LISTEN) == remote && new != *old,
                "unexpected client route in {}",
                path.display()
            );
            ensure!(
                fs::read(path)? == *old,
                "{} changed during switch",
                path.display()
            );
            util::atomic_write(path, &new)?;
            written += 1;
        }
        Ok(())
    };
    if let Err(error) = apply() {
        let restore = select(previous);
        for (path, old) in &clients[..written] {
            if let Err(e) = util::atomic_write(path, old) {
                eprintln!("Failed to restore {}: {e:#}", path.display());
            }
        }
        restore.context("failed to restore gateway selection")?;
        return Err(error.context("client configuration failed; selection restored"));
    }
    Ok(())
}

fn selection_lock(dir: &Path) -> Result<fs::File> {
    let lock = fs::File::create(dir.join("gateway.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub fn run(action: Action) -> Result<()> {
    // Predator's units run these; the drain runs as root, which home() refuses.
    if let Action::Server(task) = action {
        return match task {
            Server::Init => super::init(),
            Server::Drain => super::drain(),
            Server::CheckLogins => super::check_logins(),
            Server::Api => pace::api::serve(),
            Server::Collect => pace::collect(),
            Server::Hermes => pace::insights::hermes(),
        };
    }
    let dir = home()?.join(".cliproxy-rs");
    let agent = local_agent();
    let remote = match action {
        Action::Server(_) => unreachable!("dispatched above"),
        Action::Serve => return serve(dir),
        Action::Watch => return failover::watch(&dir, &agent),
        Action::Pace => return pace::report(),
        Action::Direct => return pace::direct::sync(&dir),
        Action::Route { mode } => return pace::route_claude(mode),
        Action::ClaudeReset => return pace::claude_reset(),
        Action::Grant { action } => {
            return match action {
                Some(action) => pace::grant::send(action),
                None => pace::grant::sync(),
            };
        }
        Action::Insights { calls } => return pace::insights::report(calls.as_deref()),
        Action::Login(login) => return login.login(),
        Action::T3 => return pace::api::configure_t3(&dir),
        Action::Status => return status(&dir, &agent),
        Action::Local => false,
        Action::Predator => true,
    };
    if remote {
        selector(&agent)?;
        private_key(&dir.join("client-key"))?;
        predator_catalog(&dir, &agent, REMOTE)
            .context("catalog check failed; selection unchanged")?;
        meters(&dir, &agent).context("Pace check failed; selection unchanged")?;
    }
    let _lock = selection_lock(&dir)?;
    switch_locked(&dir, remote)?;
    println!(
        "Selected: {}. Reopen Claude Code, Codex and OpenCode to pick up the route.",
        if remote {
            "Predator"
        } else {
            "local (native logins)"
        }
    );
    Ok(())
}

#[derive(Clone)]
struct Relay {
    dir: PathBuf,
    client: reqwest::Client,
}

fn authorized(headers: &HeaderMap, key: &str) -> bool {
    headers.get("x-api-key").is_some_and(|h| h == key)
        || headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            == Some(key)
}

fn upload(
    request: reqwest::RequestBuilder,
    body: Body,
    headers: &HeaderMap,
) -> reqwest::RequestBuilder {
    // Unknown lengths are common for chunked Sleev uploads. Both paths
    // stream: no request buffer, retry copy, or JSON reserialization.
    let stream = body.into_data_stream();
    let small = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|len| len < 32 * 1024);
    if small || headers.contains_key(header::CONTENT_ENCODING) {
        return request.body(reqwest::Body::wrap_stream(stream));
    }
    let reader = StreamReader::new(stream.map_err(std::io::Error::other));
    let encoded = ZstdEncoder::with_quality(reader, Level::Fastest);
    request
        .header(header::CONTENT_ENCODING, "zstd")
        .body(reqwest::Body::wrap_stream(ReaderStream::with_capacity(
            encoded,
            32 * 1024,
        )))
}

async fn forward(relay: Relay, request: Request) -> Result<Response> {
    let local = private_key(&relay.dir.join("client-key"))?;
    if !authorized(request.headers(), &local) {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    if !central(&relay.dir)? {
        return Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            "Local mode: reopen the client to use its native login",
        )
            .into_response());
    }
    let key = private_key(&relay.dir.join("predator-key"))?;
    let (parts, body) = request.into_parts();
    let mut url = url::Url::parse(&format!("{REMOTE}{}", parts.uri.path()))?;
    // Codex selects its catalog format by version. Never forward arbitrary
    // query fields: some clients also put credentials in the URL.
    for (name, value) in url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes()) {
        match (parts.uri.path(), name.as_ref()) {
            ("/v1/models", "client_version") => {
                if value.is_empty()
                    || value.len() > 80
                    || !value.bytes().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'+' | b'_')
                    })
                {
                    return Ok(StatusCode::BAD_REQUEST.into_response());
                }
                url.query_pairs_mut().append_pair("client_version", &value);
                break;
            }
            (_, "beta") if value == "true" => url.set_query(Some("beta=true")),
            _ => {}
        }
    }
    let post = parts.method == axum::http::Method::POST;
    if post && let Err(e) = failover::mark_used(&relay.dir) {
        // Only check frequency depends on it; never fail the generation.
        eprintln!("gateway: cannot record relay use: {e:#}");
    }
    let mut upstream = relay.client.request(parts.method, url).bearer_auth(key);
    // OpenCode can also send its own OAuth bearer. Only the selected gateway
    // key and protocol/session headers may cross the workstation boundary.
    for (name, value) in &parts.headers {
        let h = name.as_str();
        if matches!(
            h,
            "accept"
                | "content-type"
                | "content-encoding"
                | "user-agent"
                | "anthropic-version"
                | "anthropic-beta"
                | "openai-beta"
                | "originator"
                | "session-id"
                | "session_id"
                | "thread-id"
                | "thread_id"
                | "conversation_id"
                | "x-session-id"
                | "x-session-affinity"
                | "x-parent-session-affinity"
                | "x-parent-session-id"
                | "x-parent-id"
                | "x-thread-id"
                | "x-parent-thread-id"
                | "x-conversation-id"
                | "x-parent-conversation-id"
                | "x-claude-code-session-id"
                | "x-claude-code-agent-id"
                | "x-claude-code-parent-agent-id"
                | "x-openai-subagent"
                | "x-codex-beta-features"
                | "x-codex-parent-thread-id"
                | "x-codex-routing-hint"
                | "x-codex-turn-metadata"
                | "x-codex-turn-state"
                | "x-codex-window-id"
                | "x-client-request-id"
                | "x-request-id"
        ) || h.starts_with("x-stainless-")
        {
            upstream = upstream.header(name, value);
        }
    }
    if post {
        upstream = upload(upstream, body, &parts.headers);
    }
    let response = upstream.send().await?;
    let mut result = Response::builder().status(response.status());
    for (name, value) in response.headers() {
        if !matches!(
            name.as_str(),
            "connection"
                | "transfer-encoding"
                | "keep-alive"
                | "upgrade"
                | "trailer"
                | "set-cookie"
        ) {
            result = result.header(name, value);
        }
    }
    Ok(result.body(Body::from_stream(response.bytes_stream()))?)
}

async fn proxy(State(relay): State<Relay>, request: Request) -> Response {
    forward(relay, request).await.unwrap_or_else(|e| {
        eprintln!("gateway: request failed: {e:#}");
        StatusCode::BAD_GATEWAY.into_response()
    })
}

fn serve(dir: PathBuf) -> Result<()> {
    fs::create_dir_all(&dir)?;
    let key = dir.join("client-key");
    if !key.try_exists()? {
        util::atomic_write(&key, format!("sk-{}", super::secret()?).as_bytes())?;
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .pool_idle_timeout(Duration::from_secs(5))
        .build()?;
    let router = Router::new()
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .route("/v1/models", get(proxy))
        .route("/v1/responses", post(proxy))
        .route("/v1/responses/compact", post(proxy))
        .route("/v1/messages", post(proxy))
        .route("/v1/messages/count_tokens", post(proxy))
        .with_state(Relay { dir, client });
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = tokio::net::TcpListener::bind(LISTEN).await?;
            axum::serve(listener, router).await
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_compression::tokio::bufread::ZstdDecoder;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn reachable_is_not_ready_without_the_predator_key_and_enabled_models() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let router = Router::new().route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                let response = match headers.get(header::AUTHORIZATION) {
                    // Even a public catalog can't prove that this client can use the route.
                    None => r#"{"data":[{"owned_by":"anthropic"},{"owned_by":"openai"}]}"#,
                    Some(key) if key == "Bearer predator-test-key-0000000000000000" => {
                        r#"{"data":[{"owned_by":"anthropic"}]}"#
                    }
                    Some(_) => return StatusCode::UNAUTHORIZED.into_response(),
                };
                response.into_response()
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        tokio::task::spawn_blocking(move || -> Result<()> {
            let dir = tempfile::tempdir()?;
            let dir = dir.path();
            util::atomic_write(
                &dir.join("client-key"),
                b"workstation-test-key-0000000000000",
            )?;
            let check = || predator_catalog(dir, &local_agent(), &endpoint);
            assert!(check().unwrap_err().to_string().contains("HTTP 200"));
            util::atomic_write(
                &dir.join("predator-key"),
                b"predator-test-key-0000000000000000",
            )?;
            assert!(check().unwrap_err().to_string().contains("no codex models"));
            Ok(())
        })
        .await??;
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn only_plain_uploads_are_encoded_and_decoded_bytes_match() -> Result<()> {
        let client = reqwest::Client::new();
        let data = "history with spacing, quotes \" and non-ASCII é\n".repeat(4096);
        for (encoded, compress) in [(false, true), (true, false)] {
            let mut headers = HeaderMap::new();
            if encoded {
                headers.insert(header::CONTENT_ENCODING, "zstd".parse()?);
            }
            let mut req =
                upload(client.post(REMOTE), Body::from(data.clone()), &headers).build()?;
            assert_eq!(
                req.headers().contains_key(header::CONTENT_ENCODING),
                compress
            );
            let bytes =
                axum::body::to_bytes(Body::new(req.body_mut().take().unwrap()), data.len()).await?;
            if compress {
                let mut decoded = Vec::new();
                ZstdDecoder::new(bytes.as_ref())
                    .read_to_end(&mut decoded)
                    .await?;
                assert_eq!(decoded, data.as_bytes());
            } else {
                assert_eq!(bytes, data.as_bytes());
            }
        }
        Ok(())
    }
}
