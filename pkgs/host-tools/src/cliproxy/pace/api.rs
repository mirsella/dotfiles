//! Short-lived quota and routing requests. Caddy never proxies the management API.
use super::{
    Routing, apply_priority, grant, history_key, live_report, matches_report, subscriptions,
};
use crate::{agent_tools::home, cliproxy, util};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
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

// Each device can derive its own read-only key. A leaked feed key cannot
// authenticate routing, report or grant updates, and rotates with its parent.
fn feed_key(token: &str) -> String {
    format!("{:x}", Sha256::digest(format!("pace/t3/v1:{token}")))
}

pub(in crate::cliproxy) fn configure_t3(dir: &Path) -> Result<()> {
    let token = feed_key(&read_token(&dir.join("pace-api-key"))?);
    let url = format!("{BASE}/t3");
    let feed: Value = cliproxy::local_agent()
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .call()?
        .body_mut()
        .read_json()?;
    ensure!(
        feed["version"] == 1 && feed["accounts"].as_array().is_some_and(|a| !a.is_empty()),
        "empty Predator quota feed"
    );
    let base = crate::t3_settings::resolve_base_dir(&home()?, None);
    crate::t3_settings::configure_pace(&base, &url, &token)?;
    println!("Connected T3 to Predator's read-only usage limits.");
    Ok(())
}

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
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .into();
        Self::predator(dir, agent).map(Some)
    }

    pub(in crate::cliproxy) fn predator(dir: &Path, agent: ureq::Agent) -> Result<Self> {
        Ok(Self {
            agent,
            bearer: format!("Bearer {}", read_token(&dir.join("pace-api-key"))?),
        })
    }

    pub(super) fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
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

    pub(super) fn put(&self, path: &str, body: impl Serialize) -> Result<Value> {
        Ok(self
            .agent
            .put(format!("{BASE}/{path}"))
            .header("Authorization", &self.bearer)
            .send_json(body)?
            .body_mut()
            .read_json()?)
    }

    pub(super) fn set_mode(&self, mode: Routing) -> Result<Value> {
        self.put("routing", Change { mode })
    }
}

// Only the minute collector polls for reports. Reject stale or relinked accounts
// rather than serving an old subscription's report after a credential change.
fn snapshot(dir: &Path) -> Result<Value> {
    let (_, files) = subscriptions(dir)?;
    ensure!(!files.is_empty(), "no linked subscriptions");
    let keys: Vec<_> = files.iter().map(history_key).collect();
    let now = Utc::now().timestamp();
    let mut saved: Value = util::load_json(&dir.join("pace-report.json"))?;
    ensure!(
        matches_report(&saved, &keys, now, 360),
        "waiting for a matching Pace snapshot"
    );
    let mut report = live_report(dir, saved["report"].take(), &files, now)?;
    match grant::summary(dir, now) {
        Ok(Some(value)) => report["grant"] = value,
        Ok(None) => (),
        Err(e) => eprintln!("Pace API: omitting unreadable grant: {e:#}"),
    }
    Ok(report)
}

fn quota(report: &Value, now: i64) -> Result<Value> {
    let mut accounts = vec![];
    for row in report["accounts"].as_array().context("missing accounts")? {
        if row["unavailable"] == true {
            continue;
        }
        let plan = row["plan"].as_str().context("missing plan")?;
        let (id, provider, label) = match (row["provider"].as_str(), plan) {
            (Some("Claude"), "Ultra") => ("ultra", "claudeAgent", "Claude Ultra".to_owned()),
            (Some("Claude"), "Max") => ("max", "claudeAgent", "Claude Max".to_owned()),
            (Some("OpenAI"), _) => ("codex", "codex", format!("Codex {plan}")),
            _ => continue,
        };
        let limits = super::Limits::deserialize(&row["limits"])?;
        let mut windows = vec![];
        for (kind, title, w) in [
            ("session", "5h", limits.session),
            ("weekly", "Weekly", limits.weekly),
        ] {
            let Some(w) = w.filter(|w| w.reset > now && (0.0..=100.0).contains(&w.used)) else {
                continue;
            };
            let reset =
                chrono::DateTime::from_timestamp(w.reset, 0).context("invalid quota reset")?;
            windows.push(
                json!({"id":kind,"kind":kind,"label":title,"usedPercent":w.used,
                "resetsAt":reset.to_rfc3339_opts(chrono::SecondsFormat::Millis,true)}),
            );
        }
        if !windows.is_empty() {
            accounts.push(
                json!({"id":id,"label":label,"providerInstanceId":provider,"windows":windows}),
            );
        }
    }
    ensure!(!accounts.is_empty(), "no current subscription quotas");
    let grant = &report["grant"];
    if let (Some(left), Some(total)) = (grant["left"].as_f64(), grant["total"].as_f64())
        && total > 0.
    {
        accounts.push(json!({"id":"grant","label":"Anthropic grant","providerInstanceId":"opencode",
            "windows":[{"id":"credit","label":format!("${left:.2} left"),"kind":"other","usedPercent":100.*(1.-left/total)}]}));
    }
    Ok(json!({"version":1,"accounts":accounts}))
}

#[test]
fn t3_only_receives_live_windows_without_private_account_fields() -> Result<()> {
    let report = json!({"accounts":[
        {"provider":"Claude","plan":"Ultra","name":"private","limits":{"weekly":{"used":11.5,"reset":200},"session":{"used":30,"reset":101},"scoped":{}}},
        {"provider":"Claude","plan":"Max","limits":{"weekly":{"used":100,"reset":200},"session":{"used":100,"reset":100},"scoped":{}}},
        {"provider":"OpenAI","plan":"Pro 100","limits":{"weekly":{"used":3,"reset":200},"scoped":{}}},
    ]});
    let feed = quota(&report, 100)?;
    let rows = feed["accounts"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["windows"][0]["kind"], "session");
    assert_eq!(
        rows[0]["windows"][1]["resetsAt"],
        "1970-01-01T00:03:20.000Z"
    );
    assert_eq!(rows[1]["windows"].as_array().unwrap().len(), 1);
    assert_eq!(rows[1]["windows"][0]["usedPercent"], 100.);
    assert_eq!(rows[2]["providerInstanceId"], "codex");
    assert!(!feed.to_string().contains("private"));
    assert!(quota(&report, 200).is_err());
    Ok(())
}

fn change(dir: &Path, mode: Routing) -> Result<Value> {
    let _lock = cliproxy::lock_claude(dir)?;
    let priority = apply_priority(dir, mode)?;
    util::store_json(&dir.join("claude-routing.json"), &mode)?;
    Ok(json!({"routing":mode, "priority":priority}))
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

async fn authorize(State(keys): State<Keys>, mut request: Request, next: Next) -> Response {
    let Some(header) = request.headers().get(header::AUTHORIZATION) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let digest: [u8; 32] = Sha256::digest(header.as_bytes()).into();
    let Some(device) = keys.iter().position(|k| *k == digest) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    request.extensions_mut().insert(device);
    next.run(request).await
}

fn router(dir: PathBuf, keys: Keys, feeds: Keys) -> Router {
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
        .route(
            "/pace/v1/grant/turn",
            put(
                |State(dir): State<PathBuf>,
                 Extension(device): Extension<usize>,
                 Json(action): Json<grant::Claim>| {
                    run(move || grant::claim(&dir, device, action, Utc::now().timestamp()))
                },
            ),
        )
        .layer(DefaultBodyLimit::max(256))
        .route(
            "/pace/v1/grant",
            get(|State(dir): State<PathBuf>| {
                run(move || Ok(json!(grant::summary(&dir, Utc::now().timestamp())?)))
            })
            .put(
                |State(dir): State<PathBuf>,
                 Extension(device): Extension<usize>,
                 Json(update): Json<grant::Update>| {
                    run(move || grant::store(&dir, device, update, Utc::now().timestamp()))
                },
            )
            .layer(DefaultBodyLimit::max(4096)),
        )
        .layer(middleware::from_fn_with_state(keys, authorize))
        .route(
            "/pace/v1/t3",
            get(|State(dir): State<PathBuf>| {
                run(move || quota(&snapshot(&dir)?, Utc::now().timestamp()))
            })
            .layer(middleware::from_fn_with_state(feeds, authorize)),
        )
        .with_state(dir)
}

pub fn serve() -> Result<()> {
    let dir = home()?.join(".cliproxy-rs");
    let generate = |host: &str| -> Result<String> {
        let path = dir.join(format!("pace-{host}.key"));
        if !path.try_exists()? {
            util::atomic_write(&path, cliproxy::secret()?.as_bytes())?;
        }
        read_token(&path)
    };
    let tokens = [generate("main")?, generate("laptop")?];
    ensure!(tokens[0] != tokens[1], "duplicate Pace device key");
    let digest = |token: &str| Sha256::digest(format!("Bearer {token}")).into();
    let keys = tokens.each_ref().map(|t| digest(t));
    let feeds = tokens.each_ref().map(|t| digest(&feed_key(t)));
    let socket = PathBuf::from(std::env::var("RUNTIME_DIRECTORY")?).join("pace.sock");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = tokio::net::UnixListener::bind(&socket)?;
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o666))?;
            axum::serve(listener, router(dir, keys, feeds)).await
        })?;
    Ok(())
}
