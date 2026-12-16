//! A stable loopback destination for Sleev. Each request chooses one upstream
//! once, so changing the route never aborts a stream or replays a generation.
use super::{URL, home, local_agent, pace, private_key, util};
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const REMOTE: &str = "https://mirsella.mooo.com/inference";
const LISTEN: &str = "127.0.0.1:18317";

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Action {
    Status,
    Local,
    Predator,
    #[value(hide = true)]
    Serve,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    predator: bool,
}

pub(super) fn central(dir: &Path) -> Result<bool> {
    Ok(util::load_json::<Selection>(&dir.join("gateway.json"))?.predator)
}

fn backend(dir: &Path, local: String, remote: bool) -> Result<(&'static str, String)> {
    if remote {
        Ok((REMOTE, private_key(&dir.join("predator-key"))?))
    } else {
        Ok((URL, local))
    }
}

pub fn run(action: Action) -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    if matches!(action, Action::Serve) {
        return serve(dir);
    }
    let name = |remote| if remote { "predator" } else { "local" };
    let agent = local_agent();
    if matches!(action, Action::Status) {
        println!("Selected gateway: {}", name(central(&dir)?));
    }
    agent
        .get(format!("http://{LISTEN}/healthz"))
        .call()
        .context("local gateway selector unavailable")?;
    if matches!(action, Action::Status) {
        println!("Selector: listening");
        return Ok(());
    }
    let remote = matches!(action, Action::Predator);
    // Both paths need the local selector key, even when using Predator.
    let (endpoint, key) = backend(&dir, private_key(&dir.join("client-key"))?, remote)?;
    let models: Value = agent
        .get(format!("{endpoint}/v1/models"))
        .header("Authorization", format!("Bearer {key}"))
        .call()
        .context("gateway check failed; selection unchanged")?
        .body_mut()
        .read_json()?;
    let models = models["data"]
        .as_array()
        .filter(|m| !m.is_empty())
        .context("gateway has no models; selection unchanged")?;
    for (provider, owner) in [("claude", "anthropic"), ("codex", "openai")] {
        if dir.join(format!("{provider}-enabled")).try_exists()? {
            ensure!(
                models.iter().any(|m| m["owned_by"] == owner),
                "gateway has no {provider} models; selection unchanged"
            );
        }
    }
    if remote {
        let report = pace::api::Client::predator(&dir)?.report()?;
        pace::check_remote_accounts(&report, chrono::Utc::now().timestamp())?;
    }
    util::store_json(&dir.join("gateway.json"), &Selection { predator: remote })?;
    println!(
        "Selected gateway: {}. Applies to subsequent requests.",
        name(remote)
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

async fn forward(relay: Relay, request: Request) -> Result<Response> {
    let local = private_key(&relay.dir.join("client-key"))?;
    if !authorized(request.headers(), &local) {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let (endpoint, key) = backend(&relay.dir, local, central(&relay.dir)?)?;
    let (parts, body) = request.into_parts();
    let mut url = url::Url::parse(&format!("{endpoint}{}", parts.uri.path()))?;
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
        upstream = upstream.body(reqwest::Body::wrap_stream(body.into_data_stream()));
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
