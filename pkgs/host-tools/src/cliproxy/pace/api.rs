//! Short-lived applet requests only. Caddy never proxies the management API.
use super::{
    Preference, Routing, Sync, apply_priority, cached_report, history_key, live_report,
    subscriptions,
};
use crate::{agent_tools::home, cliproxy, util};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const BASE: &str = "https://mirsella.mooo.com/pace/v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    mode: Routing,
}

fn read_token(path: &Path) -> Result<String> {
    let token = cliproxy::private_key(path)?;
    ensure!(
        token.len() == 64 && token.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid Pace key"
    );
    Ok(token)
}

pub(in crate::cliproxy) struct Client {
    agent: ureq::Agent,
    bearer: String,
}

impl Client {
    pub(super) fn configured(dir: &Path) -> Result<Option<Self>> {
        if !cliproxy::gateway::central(dir)? {
            return Ok(None);
        }
        Self::predator(dir).map(Some)
    }

    pub(in crate::cliproxy) fn predator(dir: &Path) -> Result<Self> {
        Ok(Self {
            agent: ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(30)))
                .build()
                .into(),
            bearer: format!("Bearer {}", read_token(&dir.join("pace-api-key"))?),
        })
    }

    fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(self
            .agent
            .get(format!("{BASE}/{path}"))
            .header("Authorization", &self.bearer)
            .call()?
            .body_mut()
            .read_json()?)
    }

    pub(in crate::cliproxy) fn report(&self) -> Result<Value> {
        self.get("report")
    }

    pub(super) fn claude_reset(&self) -> Result<Option<i64>> {
        self.get("claude-reset")
    }

    pub(super) fn set_mode(&self, mode: Routing) -> Result<Value> {
        Ok(self
            .agent
            .put(format!("{BASE}/routing"))
            .header("Authorization", &self.bearer)
            .send_json(Change { mode })?
            .body_mut()
            .read_json()?)
    }
}

// Only the minute collector polls for reports. Reject stale or relinked accounts
// rather than serving an old subscription's report after a credential change.
fn snapshot(dir: &Path) -> Result<Value> {
    let (_, files) = subscriptions(dir)?;
    ensure!(!files.is_empty(), "no linked subscriptions");
    let keys: Vec<_> = files.iter().map(history_key).collect();
    let now = Utc::now().timestamp();
    let saved = util::load_json(&dir.join("pace-report.json"))?;
    let report =
        cached_report(saved, &keys, now, 360).context("waiting for a matching Pace snapshot")?;
    let mut report = live_report(dir, report, &files, now)?;
    report["sync"] = json!(Sync::Connected);
    Ok(report)
}

fn change(dir: &Path, mode: Routing) -> Result<Value> {
    let _lock = cliproxy::lock_claude(dir)?;
    let mut pref = Preference::read(dir)?;
    pref.update(Some(mode), Some(false))?;
    let priority = apply_priority(dir, mode, true)?;
    util::store_json(&dir.join("claude-routing.json"), &pref)?;
    Ok(json!({"routing":mode, "priority":priority, "sync":Sync::Connected}))
}

async fn run(job: impl FnOnce() -> Result<Value> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(job)
        .await
        .context("Pace task")
        .and_then(|v| v)
    {
        Ok(value) => Json(value).into_response(),
        Err(e) => {
            eprintln!("Pace API: {e:#}");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

type Keys = [[u8; 32]; 2];

async fn authorize(State(keys): State<Keys>, request: Request, next: Next) -> Response {
    let Some(header) = request.headers().get(header::AUTHORIZATION) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !keys.contains(&Sha256::digest(header.as_bytes()).into()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

fn router(dir: PathBuf, keys: Keys) -> Router {
    Router::new()
        .route(
            "/pace/v1/report",
            get(|State(dir): State<PathBuf>| run(move || snapshot(&dir))),
        )
        .route(
            "/pace/v1/claude-reset",
            get(|State(dir): State<PathBuf>| run(move || Ok(json!(super::linked_reset(&dir)?)))),
        )
        .route(
            "/pace/v1/routing",
            put(|State(dir): State<PathBuf>, Json(body): Json<Change>| {
                run(move || change(&dir, body.mode))
            }),
        )
        .layer(DefaultBodyLimit::max(256))
        .layer(middleware::from_fn_with_state(keys, authorize))
        .with_state(dir)
}

pub fn serve() -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let generate = |host: &str| -> Result<[u8; 32]> {
        let path = dir.join(format!("pace-{host}.key"));
        if !path.try_exists()? {
            util::atomic_write(&path, cliproxy::secret()?.as_bytes())?;
        }
        Ok(Sha256::digest(format!("Bearer {}", read_token(&path)?)).into())
    };
    let keys = [generate("main")?, generate("laptop")?];
    ensure!(keys[0] != keys[1], "duplicate Pace device key");
    let socket = PathBuf::from(std::env::var("RUNTIME_DIRECTORY")?).join("pace.sock");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = tokio::net::UnixListener::bind(&socket)?;
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o666))?;
            axum::serve(listener, router(dir, keys)).await
        })?;
    Ok(())
}
